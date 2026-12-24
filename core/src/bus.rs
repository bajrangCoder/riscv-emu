use crate::devices::clint::Clint;
use crate::devices::framebuffer::{self, Framebuffer};
use crate::devices::plic::Plic;
use crate::devices::test_finisher::TestFinisher;
use crate::devices::uart::Uart;
use crate::devices::virtio::{Ram, Virtio};
use crate::devices::virtio_blk::Block;
use crate::devices::virtio_input::{Input, Kind};
use crate::devices::virtio_net::Net;
use crate::trap::Exception;

pub const TEST_BASE: u64 = 0x0010_0000;
pub const TEST_SIZE: u64 = 0x1000;
pub const CLINT_BASE: u64 = 0x0200_0000;
pub const CLINT_SIZE: u64 = 0x1_0000;
pub const PLIC_BASE: u64 = 0x0c00_0000;
pub const PLIC_SIZE: u64 = 0x400_0000;
pub const UART_BASE: u64 = 0x1000_0000;
pub const UART_SIZE: u64 = 0x100;
pub const VIRTIO_BASE: u64 = 0x1000_1000;
pub const VIRTIO_SIZE: u64 = 0x1000;
/// virtio-mmio slots, one page apart: disk, network, keyboard, tablet, 4 empty.
pub const VIRTIO_SLOTS: u64 = 8;
pub const FB_BASE: u64 = 0x4000_0000;
pub const DRAM_BASE: u64 = 0x8000_0000;

/// PLIC source numbers (QEMU virt). virtio slot n uses VIRTIO_IRQ + n.
pub const VIRTIO_IRQ: usize = 1;
pub const UART_IRQ: usize = 10;

/// RAM pages that have translated code. Writing to one makes that code stale.
pub struct CodePages {
    marked: Vec<bool>,
    /// Marked pages written since the JIT last looked, by page index.
    pub stale: Vec<usize>,
}

impl CodePages {
    pub fn new(ram: usize) -> Self {
        CodePages { marked: vec![false; ram.div_ceil(0x1000)], stale: Vec::new() }
    }

    fn contains(&self, offset: usize) -> bool {
        self.marked[offset >> 12]
    }

    pub fn mark(&mut self, page: usize) {
        self.marked[page] = true;
    }

    /// RAM at `offset` was written.
    #[inline(always)]
    pub fn written(&mut self, offset: usize, len: usize) {
        for page in offset >> 12..=(offset + len - 1) >> 12 {
            if std::mem::take(&mut self.marked[page]) {
                self.stale.push(page);
            }
        }
    }
}

/// The system bus: routes physical addresses to DRAM or a device.
pub struct Bus {
    /// Never reallocated: direct mappings point into it.
    pub dram: Vec<u8>,
    pub code: CodePages,
    pub uart: Uart,
    pub clint: Clint,
    pub plic: Plic,
    pub blk: Virtio<Block>,
    pub net: Virtio<Net>,
    pub keyboard: Virtio<Input>,
    pub tablet: Virtio<Input>,
    pub fb: Framebuffer,
    pub test: TestFinisher,
    /// Address of the HTIF `tohost` word (0 = none). riscv-tests report
    /// their result by storing to it: 1 = pass, (n << 1) | 1 = test n failed.
    pub tohost: u64,
    /// Address of the HTIF `fromhost` word (0 = none), for replies.
    pub fromhost: u64,
    /// A non-zero value the guest stored to `tohost`, waiting to be served.
    pub htif_request: Option<u64>,
    /// A device register was touched (interrupt lines or exit status may have changed).
    pub attention: bool,
}

impl Bus {
    pub fn new(dram_size: usize) -> Self {
        Bus {
            dram: vec![0; dram_size],
            code: CodePages::new(dram_size),
            uart: Uart::new(),
            clint: Clint::default(),
            plic: Plic::default(),
            blk: Virtio::default(),
            net: Virtio::default(),
            keyboard: Virtio::default(),
            tablet: Virtio::new(Input::new(Kind::Tablet)),
            fb: Framebuffer::default(),
            test: TestFinisher::default(),
            tohost: 0,
            fromhost: 0,
            htif_request: None,
            attention: false,
        }
    }

    /// Offset into DRAM if `[addr, addr+size)` lies entirely inside it.
    #[inline(always)]
    fn dram_offset(&self, addr: u64, size: u64) -> Option<usize> {
        let off = addr.wrapping_sub(DRAM_BASE);
        if addr >= DRAM_BASE && off.checked_add(size)? <= self.dram.len() as u64 {
            Some(off as usize)
        } else {
            None
        }
    }

    /// Host address of the RAM page holding `pa`, if accesses to it may skip
    /// the bus entirely. Stores may not when something watches the page:
    /// translated code (see `code`) or the HTIF mailbox.
    pub fn direct_page(&self, pa: u64, store: bool) -> Option<u64> {
        let page = pa & !0xfff;
        let at = self.dram_offset(page, 0x1000)?;
        if store && (self.code.contains(at) || self.tohost & !0xfff == page) {
            return None;
        }
        Some(self.dram.as_ptr() as u64 + at as u64)
    }

    /// Little-endian load of 1, 2, 4 or 8 bytes. Misaligned accesses are allowed.
    #[inline(always)]
    pub fn load(&mut self, addr: u64, size: u8) -> Result<u64, Exception> {
        if let Some(o) = self.dram_offset(addr, size as u64) {
            let m = &self.dram;
            return Ok(match size {
                1 => m[o] as u64,
                2 => u16::from_le_bytes([m[o], m[o + 1]]) as u64,
                4 => u32::from_le_bytes(m[o..o + 4].try_into().unwrap()) as u64,
                _ => u64::from_le_bytes(m[o..o + 8].try_into().unwrap()),
            });
        }
        self.load_mmio(addr, size)
    }

    #[cold]
    fn load_mmio(&mut self, addr: u64, size: u8) -> Result<u64, Exception> {
        if (FB_BASE..FB_BASE + framebuffer::SIZE as u64).contains(&addr) {
            return self.fb.read((addr - FB_BASE) as usize, size).ok_or(Exception::LoadAccessFault(addr));
        }
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            self.attention = true;
            return Ok(self.uart.read(addr - UART_BASE) as u64);
        }
        if (CLINT_BASE..CLINT_BASE + CLINT_SIZE).contains(&addr) {
            return Ok(self.clint.read(addr - CLINT_BASE, size));
        }
        if (VIRTIO_BASE..VIRTIO_BASE + VIRTIO_SLOTS * VIRTIO_SIZE).contains(&addr) {
            let (slot, reg) = ((addr - VIRTIO_BASE) / VIRTIO_SIZE, addr % VIRTIO_SIZE);
            return Ok(match slot {
                0 => self.blk.read(reg, size),
                1 => self.net.read(reg, size),
                2 => self.keyboard.read(reg, size),
                3 => self.tablet.read(reg, size),
                _ => Virtio::<Block>::default().read(reg, size), // no device
            });
        }
        if (PLIC_BASE..PLIC_BASE + PLIC_SIZE).contains(&addr) {
            self.attention = true; // a claim changes what is pending
            return Ok(self.plic.read(addr - PLIC_BASE) as u64);
        }
        if (TEST_BASE..TEST_BASE + TEST_SIZE).contains(&addr) {
            return Ok(0);
        }
        Err(Exception::LoadAccessFault(addr))
    }

    #[inline(always)]
    pub fn store(&mut self, addr: u64, size: u8, value: u64) -> Result<(), Exception> {
        if let Some(o) = self.dram_offset(addr, size as u64) {
            let bytes = value.to_le_bytes();
            self.dram[o..o + size as usize].copy_from_slice(&bytes[..size as usize]);
            self.code.written(o, size as usize);
            if addr == self.tohost && value != 0 {
                self.htif_request = Some(value);
                self.attention = true;
            }
            return Ok(());
        }
        self.store_mmio(addr, size, value)
    }

    #[cold]
    fn store_mmio(&mut self, addr: u64, size: u8, value: u64) -> Result<(), Exception> {
        if (FB_BASE..FB_BASE + framebuffer::SIZE as u64).contains(&addr) {
            return self.fb.write((addr - FB_BASE) as usize, size, value).ok_or(Exception::StoreAccessFault(addr));
        }
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            self.attention = true;
            self.uart.write(addr - UART_BASE, value as u8);
            return Ok(());
        }
        if (CLINT_BASE..CLINT_BASE + CLINT_SIZE).contains(&addr) {
            self.attention = true;
            self.clint.write(addr - CLINT_BASE, size, value);
            return Ok(());
        }
        if (VIRTIO_BASE..VIRTIO_BASE + VIRTIO_SLOTS * VIRTIO_SIZE).contains(&addr) {
            self.attention = true;
            let (slot, reg) = ((addr - VIRTIO_BASE) / VIRTIO_SIZE, addr % VIRTIO_SIZE);
            match slot {
                0 => self.blk.write(reg, size, value),
                1 => self.net.write(reg, size, value),
                2 => self.keyboard.write(reg, size, value),
                3 => self.tablet.write(reg, size, value),
                _ => {}
            }
            self.run_virtio();
            return Ok(());
        }
        if (PLIC_BASE..PLIC_BASE + PLIC_SIZE).contains(&addr) {
            self.attention = true;
            self.plic.write(addr - PLIC_BASE, value as u32);
            return Ok(());
        }
        if (TEST_BASE..TEST_BASE + TEST_SIZE).contains(&addr) {
            self.attention = true;
            self.test.write(addr - TEST_BASE, value);
            return Ok(());
        }
        Err(Exception::StoreAccessFault(addr))
    }

    /// Serve every virtio device whose doorbell rang. Devices DMA straight
    /// into guest RAM and requests complete synchronously.
    pub fn run_virtio(&mut self) {
        let mut ram = Ram { mem: &mut self.dram, code: &mut self.code, base: DRAM_BASE };
        if self.blk.notified {
            self.blk.process(&mut ram);
        }
        if self.net.notified {
            self.net.process(&mut ram);
        }
        if self.keyboard.notified {
            self.keyboard.process(&mut ram);
        }
        if self.tablet.notified {
            self.tablet.process(&mut ram);
        }
    }

    /// Interrupt lines of the virtio slots, in slot order.
    pub fn virtio_irqs(&self) -> [bool; 4] {
        [self.blk.irq_line(), self.net.irq_line(), self.keyboard.irq_line(), self.tablet.irq_line()]
    }

    /// Copy a blob into DRAM (used by the loaders).
    pub fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let o = self.dram_offset(addr, data.len() as u64).ok_or_else(|| {
            format!(
                "segment {addr:#x}..{:#x} is outside DRAM ({DRAM_BASE:#x}..{:#x})",
                addr + data.len() as u64,
                DRAM_BASE + self.dram.len() as u64
            )
        })?;
        self.dram[o..o + data.len()].copy_from_slice(data);
        Ok(())
    }
}
