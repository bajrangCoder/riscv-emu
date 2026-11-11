//! Control and status registers: machine mode + user mode (no S-mode yet).

pub const MSTATUS: u16 = 0x300;
pub const MISA: u16 = 0x301;
pub const MIE: u16 = 0x304;
pub const MTVEC: u16 = 0x305;
pub const MENVCFG: u16 = 0x30a;
pub const MCOUNTEREN: u16 = 0x306;
pub const MCOUNTINHIBIT: u16 = 0x320;
pub const MSCRATCH: u16 = 0x340;
pub const MEPC: u16 = 0x341;
pub const MCAUSE: u16 = 0x342;
pub const MTVAL: u16 = 0x343;
pub const MIP: u16 = 0x344;
pub const TSELECT: u16 = 0x7a0;
pub const TDATA1: u16 = 0x7a1;
pub const TDATA2: u16 = 0x7a2;
pub const TDATA3: u16 = 0x7a3;
pub const MCYCLE: u16 = 0xb00;
pub const MINSTRET: u16 = 0xb02;
pub const CYCLE: u16 = 0xc00;
pub const TIME: u16 = 0xc01;
pub const INSTRET: u16 = 0xc02;
pub const MVENDORID: u16 = 0xf11;
pub const MARCHID: u16 = 0xf12;
pub const MIMPID: u16 = 0xf13;
pub const MHARTID: u16 = 0xf14;
pub const MCONFIGPTR: u16 = 0xf15;

pub const MSTATUS_MIE: u64 = 1 << 3;
pub const MSTATUS_MPIE: u64 = 1 << 7;
pub const MSTATUS_MPP: u64 = 3 << 11;
/// UXL = 2: U-mode is 64-bit. Read-only.
const MSTATUS_UXL_64: u64 = 2 << 32;
const MSTATUS_WRITABLE: u64 = MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP;

/// MXL=2 (64-bit) plus the extensions we implement: A, C, I, M, U.
const MISA_VALUE: u64 = (2 << 62) | (1 << 0) | (1 << 2) | (1 << 8) | (1 << 12) | (1 << 20);

pub struct Csr {
    regs: Box<[u64; 4096]>,
    /// Retired instructions. Also used as cycle and time until we model a clock.
    pub instret: u64,
    /// Set when an instruction wrote minstret/mcycle: that instruction must not count itself.
    pub instret_written: bool,
}

impl Default for Csr {
    fn default() -> Self {
        Self::new()
    }
}

impl Csr {
    pub fn new() -> Self {
        Csr { regs: Box::new([0; 4096]), instret: 0, instret_written: false }
    }

    /// Whether this CSR is implemented. Accessing anything else is an illegal instruction.
    pub fn exists(addr: u16) -> bool {
        matches!(
            addr,
            MSTATUS
                | MISA
                | MIE
                | MTVEC
                | MCOUNTEREN
                | MENVCFG
                | MCOUNTINHIBIT
                | 0x323..=0x33f // mhpmevent3..31
                | MSCRATCH
                | MEPC
                | MCAUSE
                | MTVAL
                | MIP
                | 0x3a0..=0x3af // pmpcfg0..15
                | 0x3b0..=0x3ef // pmpaddr0..63
                | TSELECT
                | TDATA1
                | TDATA2
                | TDATA3
                | 0xb00..=0xb1f // mcycle, minstret, mhpmcounter3..31
                | 0xc00..=0xc1f // cycle, time, instret, hpmcounter3..31
                | MVENDORID
                | MARCHID
                | MIMPID
                | MHARTID
                | MCONFIGPTR
        )
    }

    /// The lowest privilege level that may access this CSR (address bits 9:8).
    pub fn required_mode(addr: u16) -> u8 {
        ((addr >> 8) & 3) as u8
    }

    pub fn is_read_only(addr: u16) -> bool {
        addr >> 10 == 0b11
    }

    pub fn read(&self, addr: u16) -> u64 {
        match addr {
            CYCLE | TIME | INSTRET | MCYCLE | MINSTRET => self.instret,
            MSTATUS => self.regs[MSTATUS as usize] | MSTATUS_UXL_64,
            MISA => MISA_VALUE,
            // No hardware performance counters or debug triggers (tdata1 type 0 = none).
            0x323..=0x33f | 0xb03..=0xb1f | 0xc03..=0xc1f | TSELECT..=TDATA3 => 0,
            MVENDORID | MARCHID | MIMPID | MHARTID | MCONFIGPTR => 0,
            _ => self.regs[addr as usize & 0xfff],
        }
    }

    pub fn write(&mut self, addr: u16, value: u64) {
        match addr {
            MCYCLE | MINSTRET => {
                self.instret = value;
                self.instret_written = true;
            }
            MSTATUS => {
                let mut v = value & MSTATUS_WRITABLE;
                // MPP is WARL: only M (3) and U (0) exist, anything else becomes U.
                if (v & MSTATUS_MPP) >> 11 != 3 {
                    v &= !MSTATUS_MPP;
                }
                self.regs[MSTATUS as usize] = v;
            }
            MEPC => self.regs[MEPC as usize] = value & !1,
            MTVEC => self.regs[MTVEC as usize] = value & !2, // modes 0 (direct) and 1 (vectored)
            MCOUNTEREN => self.regs[MCOUNTEREN as usize] = value & 0xffff_ffff,
            MISA | TSELECT..=TDATA3 | 0x323..=0x33f | 0xb03..=0xb1f => {}
            _ if Self::is_read_only(addr) => {}
            _ => self.regs[addr as usize & 0xfff] = value,
        }
    }

    pub fn inhibit_instret(&self) -> bool {
        self.regs[MCOUNTINHIBIT as usize] & 0b100 != 0
    }
}
