//! Core-Local Interruptor (SiFive CLINT, as on QEMU virt): the machine timer
//! (`mtime`/`mtimecmp`) and the machine software interrupt (`msip`).
//!
//! Time model: `mtime` runs at 10 MHz (QEMU virt's timebase). While the guest
//! executes it advances one tick every [`INSTRUCTIONS_PER_TICK`] instructions,
//! i.e. real time at ~100 MIPS. While the guest sleeps in WFI the host
//! advances it with [`crate::Machine::advance_time`].

pub const TIMEBASE_HZ: u64 = 10_000_000;
pub const INSTRUCTIONS_PER_TICK: u32 = 10;

const MSIP: u64 = 0x0000;
const MTIMECMP: u64 = 0x4000;
const MTIME: u64 = 0xbff8;

pub struct Clint {
    pub msip: u32,
    pub mtimecmp: u64,
    pub mtime: u64,
    subtick: u32,
}

impl Default for Clint {
    fn default() -> Self {
        Clint { msip: 0, mtimecmp: u64::MAX, mtime: 0, subtick: 0 }
    }
}

/// Mask for an access of `size` bytes.
fn mask(size: u8) -> u64 {
    if size >= 8 {
        u64::MAX
    } else {
        (1 << (size as u64 * 8)) - 1
    }
}

impl Clint {
    /// Account one executed instruction. Returns true when `mtime` advanced.
    #[inline(always)]
    pub fn tick(&mut self) -> bool {
        self.subtick += 1;
        if self.subtick >= INSTRUCTIONS_PER_TICK {
            self.subtick = 0;
            self.mtime = self.mtime.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Account `n` executed instructions at once.
    pub fn advance(&mut self, n: u32) {
        let total = self.subtick + n;
        self.subtick = total % INSTRUCTIONS_PER_TICK;
        self.mtime = self.mtime.wrapping_add((total / INSTRUCTIONS_PER_TICK) as u64);
    }

    pub fn timer_pending(&self) -> bool {
        self.mtime >= self.mtimecmp
    }

    /// Which register an offset falls in: (register base, current value).
    fn reg(&self, offset: u64) -> Option<(u64, u64)> {
        match offset {
            MSIP..=0x3 => Some((MSIP, self.msip as u64)),
            MTIMECMP..=0x4007 => Some((MTIMECMP, self.mtimecmp)),
            MTIME..=0xbfff => Some((MTIME, self.mtime)),
            _ => None,
        }
    }

    /// Supports 4- and 8-byte accesses, including 32-bit halves of the 64-bit registers.
    pub fn read(&self, offset: u64, size: u8) -> u64 {
        match self.reg(offset) {
            Some((base, value)) => (value >> ((offset - base) * 8)) & mask(size),
            None => 0,
        }
    }

    pub fn write(&mut self, offset: u64, size: u8, value: u64) {
        let Some((base, old)) = self.reg(offset) else { return };
        let shift = (offset - base) * 8;
        let m = mask(size) << shift;
        let new = (old & !m) | ((value << shift) & m);
        match base {
            MSIP => self.msip = (new & 1) as u32,
            MTIMECMP => self.mtimecmp = new,
            _ => self.mtime = new,
        }
    }
}
