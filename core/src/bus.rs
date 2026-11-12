use crate::devices::clint::Clint;
use crate::devices::plic::Plic;
use crate::devices::test_finisher::TestFinisher;
use crate::devices::uart::Uart;
use crate::devices::virtio_blk::{Ram, VirtioBlk};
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
pub const DRAM_BASE: u64 = 0x8000_0000;

/// PLIC source numbers (QEMU virt).
pub const VIRTIO_IRQ: usize = 1;
pub const UART_IRQ: usize = 10;

/// The system bus: routes physical addresses to DRAM or a device.
pub struct Bus {
    pub dram: Vec<u8>,
    pub uart: Uart,
    pub clint: Clint,
    pub plic: Plic,
    pub virtio: VirtioBlk,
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
            uart: Uart::new(),
            clint: Clint::default(),
            plic: Plic::default(),
            virtio: VirtioBlk::default(),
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
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            self.attention = true;
            return Ok(self.uart.read(addr - UART_BASE) as u64);
        }
        if (CLINT_BASE..CLINT_BASE + CLINT_SIZE).contains(&addr) {
            return Ok(self.clint.read(addr - CLINT_BASE, size));
        }
        if (VIRTIO_BASE..VIRTIO_BASE + VIRTIO_SIZE).contains(&addr) {
            return Ok(self.virtio.read(addr - VIRTIO_BASE) as u64);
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
        if (VIRTIO_BASE..VIRTIO_BASE + VIRTIO_SIZE).contains(&addr) {
            self.attention = true;
            self.virtio.write(addr - VIRTIO_BASE, value as u32);
            if self.virtio.notified {
                // DMA straight into guest RAM; requests complete synchronously.
                let mut ram = Ram { mem: &mut self.dram, base: DRAM_BASE };
                self.virtio.process(&mut ram);
            }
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
