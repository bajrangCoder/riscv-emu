use crate::devices::test_finisher::TestFinisher;
use crate::devices::uart::Uart;
use crate::trap::Exception;

pub const TEST_BASE: u64 = 0x0010_0000;
pub const TEST_SIZE: u64 = 0x1000;
pub const UART_BASE: u64 = 0x1000_0000;
pub const UART_SIZE: u64 = 0x100;
pub const DRAM_BASE: u64 = 0x8000_0000;

/// The system bus: routes physical addresses to DRAM or a device.
pub struct Bus {
    pub dram: Vec<u8>,
    pub uart: Uart,
    pub test: TestFinisher,
    /// Address of the HTIF `tohost` word (0 = none). riscv-tests report
    /// their result by storing to it: 1 = pass, (n << 1) | 1 = test n failed.
    pub tohost: u64,
}

impl Bus {
    pub fn new(dram_size: usize) -> Self {
        Bus {
            dram: vec![0; dram_size],
            uart: Uart::new(),
            test: TestFinisher::default(),
            tohost: 0,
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
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            return Ok(self.uart.read(addr - UART_BASE) as u64);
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
                self.test.htif_exit(value);
            }
            return Ok(());
        }
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            self.uart.write(addr - UART_BASE, value as u8);
            return Ok(());
        }
        if (TEST_BASE..TEST_BASE + TEST_SIZE).contains(&addr) {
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
