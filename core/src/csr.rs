//! Control and status registers for M, S and U mode.
//!
//! Supervisor registers that are "views" of machine registers (sstatus, sie,
//! sip) are not stored separately: reads and writes go through masks onto
//! mstatus / mie / mip, exactly as the privileged spec describes.

// ---- floating point (fflags and frm are views of fcsr) ----
pub const FFLAGS: u16 = 0x001;
pub const FRM: u16 = 0x002;
pub const FCSR: u16 = 0x003;

// ---- supervisor ----
pub const SSTATUS: u16 = 0x100;
pub const SIE: u16 = 0x104;
pub const STVEC: u16 = 0x105;
pub const SCOUNTEREN: u16 = 0x106;
pub const SENVCFG: u16 = 0x10a;
pub const SSCRATCH: u16 = 0x140;
pub const SEPC: u16 = 0x141;
pub const SCAUSE: u16 = 0x142;
pub const STVAL: u16 = 0x143;
pub const SIP: u16 = 0x144;
/// Sstc: supervisor timer compare (fires STIP when time >= stimecmp).
pub const STIMECMP: u16 = 0x14d;
pub const SATP: u16 = 0x180;

// ---- machine ----
pub const MSTATUS: u16 = 0x300;
pub const MISA: u16 = 0x301;
pub const MEDELEG: u16 = 0x302;
pub const MIDELEG: u16 = 0x303;
pub const MIE: u16 = 0x304;
pub const MTVEC: u16 = 0x305;
pub const MCOUNTEREN: u16 = 0x306;
pub const MENVCFG: u16 = 0x30a;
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

// ---- mstatus fields ----
pub const MSTATUS_SIE: u64 = 1 << 1;
pub const MSTATUS_MIE: u64 = 1 << 3;
pub const MSTATUS_SPIE: u64 = 1 << 5;
pub const MSTATUS_MPIE: u64 = 1 << 7;
pub const MSTATUS_SPP: u64 = 1 << 8;
pub const MSTATUS_MPP: u64 = 3 << 11;
/// Floating-point unit state: 0 = off (FP instructions are illegal), 3 = dirty.
pub const MSTATUS_FS: u64 = 3 << 13;
/// Summary: some extension state is dirty. Read-only, derived from FS.
const MSTATUS_SD: u64 = 1 << 63;
pub const MSTATUS_MPRV: u64 = 1 << 17;
pub const MSTATUS_SUM: u64 = 1 << 18;
pub const MSTATUS_MXR: u64 = 1 << 19;
pub const MSTATUS_TVM: u64 = 1 << 20;
pub const MSTATUS_TW: u64 = 1 << 21;
pub const MSTATUS_TSR: u64 = 1 << 22;
/// UXL = SXL = 2: U- and S-mode are 64-bit. Read-only.
const MSTATUS_XLEN: u64 = (2 << 32) | (2 << 34);
const SSTATUS_UXL: u64 = 3 << 32;

// ---- menvcfg fields ----
/// Sstc enable: stimecmp exists and drives STIP.
pub const MENVCFG_STCE: u64 = 1 << 63;
/// Svadu enable: hardware updates PTE A/D bits.
pub const MENVCFG_ADUE: u64 = 1 << 61;
const MENVCFG_WRITABLE: u64 = MENVCFG_STCE | MENVCFG_ADUE | 1; // + FIOM

// ---- interrupt bits (mip / mie) ----
pub const IRQ_SSI: u64 = 1;
pub const IRQ_MSI: u64 = 3;
pub const IRQ_STI: u64 = 5;
pub const IRQ_MTI: u64 = 7;
pub const IRQ_SEI: u64 = 9;
pub const IRQ_MEI: u64 = 11;
const S_INTERRUPTS: u64 = (1 << IRQ_SSI) | (1 << IRQ_STI) | (1 << IRQ_SEI);
const ALL_INTERRUPTS: u64 = S_INTERRUPTS | (1 << IRQ_MSI) | (1 << IRQ_MTI) | (1 << IRQ_MEI);

/// Exceptions S-mode may handle: everything except ecall-from-M (11) and reserved codes.
const DELEGABLE_EXCEPTIONS: u64 = 0xb3ff;

/// Sv39 virtual memory is implemented (see mmu.rs). With this false, satp
/// would be Bare-only, SFENCE.VMA illegal and SUM/MXR/TVM read-only zero,
/// which is what the spec requires of an S-mode without virtual memory.
pub const VM_SUPPORTED: bool = true;
pub const SATP_MODE_SV39: u64 = 8;

/// MXL=2 (64-bit) + A, C, D, F, I, M, S, U.
const MISA_VALUE: u64 =
    (2 << 62) | (1 << 0) | (1 << 2) | (1 << 3) | (1 << 5) | (1 << 8) | (1 << 12) | (1 << 18) | (1 << 20);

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
        let mut csr = Csr { regs: Box::new([0; 4096]), instret: 0, instret_written: false };
        csr.regs[STIMECMP as usize] = u64::MAX; // no supervisor timer until armed
        csr
    }

    /// Sstc is enabled: STIP follows `time >= stimecmp`.
    #[inline(always)]
    pub fn sstc(&self) -> bool {
        self.raw(MENVCFG) & MENVCFG_STCE != 0
    }

    /// Whether this CSR is implemented. Accessing anything else is an illegal instruction.
    pub fn exists(addr: u16) -> bool {
        matches!(
            addr,
            FFLAGS..=FCSR
                | SSTATUS
                | SIE
                | STVEC
                | SCOUNTEREN
                | SENVCFG
                | SSCRATCH
                | SEPC
                | SCAUSE
                | STVAL
                | SIP
                | SATP
                | STIMECMP
                | MSTATUS
                | MISA
                | MEDELEG
                | MIDELEG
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
                | TSELECT..=TDATA3
                | 0xb00..=0xb1f // mcycle, minstret, mhpmcounter3..31
                | 0xc00..=0xc1f // cycle, time, instret, hpmcounter3..31
                | MVENDORID..=MCONFIGPTR
        )
    }

    /// The lowest privilege level that may access this CSR (address bits 9:8).
    pub fn required_mode(addr: u16) -> u8 {
        ((addr >> 8) & 3) as u8
    }

    pub fn is_read_only(addr: u16) -> bool {
        addr >> 10 == 0b11
    }

    #[inline(always)]
    pub fn raw(&self, addr: u16) -> u64 {
        self.regs[addr as usize]
    }

    #[inline(always)]
    pub fn set_raw(&mut self, addr: u16, value: u64) {
        self.regs[addr as usize] = value;
    }

    /// Host address of a stored CSR, for generated code.
    pub(crate) fn address(&self, addr: u16) -> usize {
        &self.regs[addr as usize] as *const u64 as usize
    }

    fn sstatus_mask() -> u64 {
        let vm = if VM_SUPPORTED { MSTATUS_SUM | MSTATUS_MXR } else { 0 };
        MSTATUS_SIE | MSTATUS_SPIE | MSTATUS_SPP | MSTATUS_FS | vm
    }

    fn sd(&self) -> u64 {
        if self.raw(MSTATUS) & MSTATUS_FS == MSTATUS_FS { MSTATUS_SD } else { 0 }
    }

    pub fn read(&self, addr: u16) -> u64 {
        match addr {
            // TIME is served by the CPU from the CLINT; this is only a fallback.
            CYCLE | TIME | INSTRET | MCYCLE | MINSTRET => self.instret,
            FFLAGS => self.raw(FCSR) & 0x1f,
            FRM => self.raw(FCSR) >> 5 & 7,
            MSTATUS => self.raw(MSTATUS) | MSTATUS_XLEN | self.sd(),
            SSTATUS => (self.raw(MSTATUS) & Self::sstatus_mask()) | (MSTATUS_XLEN & SSTATUS_UXL) | self.sd(),
            SIE => self.raw(MIE) & self.raw(MIDELEG),
            SIP => self.raw(MIP) & self.raw(MIDELEG),
            MISA => MISA_VALUE,
            // No hardware performance counters or debug triggers (tdata1 type 0 = none).
            0x323..=0x33f | 0xb03..=0xb1f | 0xc03..=0xc1f | TSELECT..=TDATA3 => 0,
            MVENDORID..=MCONFIGPTR => 0,
            _ => self.raw(addr & 0xfff),
        }
    }

    pub fn write(&mut self, addr: u16, value: u64) {
        let merge = |old: u64, new: u64, mask: u64| (old & !mask) | (new & mask);
        match addr {
            MCYCLE | MINSTRET => {
                self.instret = value;
                self.instret_written = true;
            }
            FFLAGS => self.set_raw(FCSR, merge(self.raw(FCSR), value, 0x1f)),
            FRM => self.set_raw(FCSR, merge(self.raw(FCSR), value << 5, 0xe0)),
            FCSR => self.set_raw(FCSR, value & 0xff),
            MSTATUS => {
                let vm = if VM_SUPPORTED { MSTATUS_SUM | MSTATUS_MXR | MSTATUS_TVM } else { 0 };
                let writable = MSTATUS_SIE
                    | MSTATUS_MIE
                    | MSTATUS_SPIE
                    | MSTATUS_MPIE
                    | MSTATUS_SPP
                    | MSTATUS_MPP
                    | MSTATUS_FS
                    | MSTATUS_MPRV
                    | MSTATUS_TW
                    | MSTATUS_TSR
                    | vm;
                let mut v = merge(self.raw(MSTATUS), value, writable);
                // MPP is WARL: 2 (reserved) is not a mode; leave the old value.
                if (v & MSTATUS_MPP) >> 11 == 2 {
                    v = (v & !MSTATUS_MPP) | (self.raw(MSTATUS) & MSTATUS_MPP);
                }
                self.set_raw(MSTATUS, v);
            }
            SSTATUS => {
                let v = merge(self.raw(MSTATUS), value, Self::sstatus_mask());
                self.set_raw(MSTATUS, v);
            }
            MEDELEG => self.set_raw(MEDELEG, value & DELEGABLE_EXCEPTIONS),
            MIDELEG => self.set_raw(MIDELEG, value & S_INTERRUPTS),
            MIE => self.set_raw(MIE, value & ALL_INTERRUPTS),
            // Software can set/clear the S-level pending bits; M-level ones come
            // from devices, and with Sstc on, STIP comes from the comparator.
            MIP => {
                let mask = if self.sstc() { S_INTERRUPTS & !(1 << IRQ_STI) } else { S_INTERRUPTS };
                let v = merge(self.raw(MIP), value, mask);
                self.set_raw(MIP, v);
            }
            MENVCFG => self.set_raw(MENVCFG, value & MENVCFG_WRITABLE),
            SIE => {
                let mask = self.raw(MIDELEG);
                let v = merge(self.raw(MIE), value, mask);
                self.set_raw(MIE, v);
            }
            SIP => {
                let mask = self.raw(MIDELEG) & (1 << IRQ_SSI);
                let v = merge(self.raw(MIP), value, mask);
                self.set_raw(MIP, v);
            }
            SATP => {
                // WARL on MODE: unsupported modes leave satp unchanged.
                let mode = value >> 60;
                if mode == 0 || (VM_SUPPORTED && mode == SATP_MODE_SV39) {
                    self.set_raw(SATP, value);
                }
            }
            MEPC | SEPC => self.set_raw(addr, value & !1),
            MTVEC | STVEC => self.set_raw(addr, value & !2), // modes 0 (direct) / 1 (vectored)
            MCOUNTEREN | SCOUNTEREN => self.set_raw(addr, value & 0xffff_ffff),
            MISA | TSELECT..=TDATA3 | 0x323..=0x33f | 0xb03..=0xb1f => {}
            _ if Self::is_read_only(addr) => {}
            _ => self.set_raw(addr & 0xfff, value),
        }
    }

    pub fn inhibit_instret(&self) -> bool {
        self.raw(MCOUNTINHIBIT) & 0b100 != 0
    }

    /// Hardware (CLINT/PLIC) raises or lowers an M-level pending bit.
    pub fn set_pending(&mut self, irq: u64, pending: bool) {
        let mip = self.raw(MIP);
        self.set_raw(MIP, if pending { mip | 1 << irq } else { mip & !(1 << irq) });
    }
}
