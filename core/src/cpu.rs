use crate::bus::{Bus, DRAM_BASE};
use crate::csr::{self, Csr};
use crate::decode::{compressed_table, imm_b, imm_i, imm_j, imm_s, imm_u};
use crate::fpu::{self, Fmt, Round, F32, F64};
use crate::jit::Outcome;
use crate::mmu::{Access, DirectMap, Tlb};
use crate::trap::Exception;

pub const ABI_NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5",
    "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4", "t5", "t6",
];

pub const MODE_USER: u8 = 0;
pub const MODE_SUPERVISOR: u8 = 1;
pub const MODE_MACHINE: u8 = 3;

#[inline(always)]
fn sext32(v: u32) -> u64 {
    v as i32 as i64 as u64
}

pub struct Cpu {
    pub regs: [u64; 32],
    /// FP registers. Singles are NaN-boxed (upper 32 bits all ones).
    pub fregs: [u64; 32],
    pub pc: u64,
    pub mode: u8,
    pub csr: Csr,
    pub bus: Bus,
    /// LR/SC reservation address.
    reservation: Option<u64>,
    /// PC of the next instruction; jumps and branches overwrite it.
    next_pc: u64,
    /// Stalled in WFI until an interrupt becomes pending (in mip & mie).
    pub wfi: bool,
    pub tlb: Tlb,
    /// Cached "is Sv39 translation on" for fetches and for loads/stores.
    /// Recomputed by `update_paging` whenever satp, mstatus or the mode changes.
    pub(crate) xlate_fetch: bool,
    pub(crate) xlate_data: bool,
    /// Fast path for RAM accesses; see `mmu::DirectMap`.
    pub(crate) direct: Box<DirectMap>,
    /// Which of its contexts fetches and loads/stores use now.
    pub(crate) fetch_context: usize,
    pub(crate) data_context: usize,
    pub(crate) mxr: bool,
    /// Result of the last callback from generated code.
    pub(crate) jit_outcome: Outcome,
    /// Pre-expanded compressed instructions (see `decode::compressed_table`).
    rvc: &'static [u32; 65536],
}

impl Cpu {
    pub fn new(bus: Bus) -> Self {
        Cpu {
            regs: [0; 32],
            fregs: [0; 32],
            pc: DRAM_BASE,
            mode: MODE_MACHINE,
            csr: Csr::new(),
            bus,
            reservation: None,
            next_pc: DRAM_BASE,
            wfi: false,
            tlb: Tlb::default(),
            xlate_fetch: false,
            xlate_data: false,
            direct: Box::default(),
            fetch_context: MODE_MACHINE as usize,
            data_context: MODE_MACHINE as usize,
            mxr: false,
            jit_outcome: Outcome::Done,
            rvc: compressed_table(),
        }
    }

    #[inline(always)]
    fn fetch16(&mut self, addr: u64) -> Result<u32, Exception> {
        // Instructions are 2-byte aligned, so a halfword never straddles a page.
        let pa = self.translate(addr, Access::Fetch)?;
        self.bus
            .load(pa, 2)
            .map(|v| v as u32)
            .map_err(|_| Exception::InstructionAccessFault(addr))
    }

    /// Fetch the instruction at `pc`. Returns (32-bit form, length in bytes).
    #[inline(always)]
    fn fetch(&mut self) -> Result<(u32, u64), Exception> {
        // Fast path: one translation and one 4-byte read when the word can't
        // cross a page (DRAM is page-aligned, so it can't run off the end).
        if self.pc & 0xfff <= 0xffc {
            if let Some(word) = self.fetch_word()? {
                return if word & 3 != 3 {
                    self.expand(word & 0xffff).map(|inst| (inst, 2))
                } else {
                    Ok((word, 4))
                };
            }
        }
        let lo = self.fetch16(self.pc)?;
        if lo & 3 != 3 {
            self.expand(lo).map(|inst| (inst, 2))
        } else {
            let hi = self.fetch16(self.pc.wrapping_add(2))?;
            Ok((lo | hi << 16, 4))
        }
    }

    #[inline(always)]
    fn expand(&self, half: u32) -> Result<u32, Exception> {
        match self.rvc[half as usize] {
            0 => Err(Exception::IllegalInstruction(half as u64)),
            inst => Ok(inst),
        }
    }

    /// The raw instruction at `pc`, formatted for diagnostics.
    pub fn peek_inst(&mut self) -> String {
        match self.fetch16(self.pc) {
            Ok(lo) if lo & 3 != 3 => format!("{lo:04x}"),
            Ok(lo) => match self.fetch16(self.pc.wrapping_add(2)) {
                Ok(hi) => format!("{:08x}", lo | hi << 16),
                Err(_) => "????".into(),
            },
            Err(_) => "????".into(),
        }
    }

    /// Execute one instruction. On error, `pc` still points at the faulting instruction.
    #[inline(always)]
    pub fn step(&mut self) -> Result<(), Exception> {
        if self.wfi {
            // WFI wakes on any locally enabled pending interrupt, even if it
            // is globally disabled (then execution just continues after WFI).
            if self.csr.raw(csr::MIP) & self.csr.raw(csr::MIE) == 0 {
                return Ok(());
            }
            self.wfi = false;
        }
        if let Some(irq) = self.pending_interrupt() {
            self.trap(irq, 0, true);
            return Ok(());
        }
        let (inst, len) = self.fetch()?;
        self.next_pc = self.pc.wrapping_add(len);
        if let Err(e) = self.execute(inst, len) {
            // mtval must hold the instruction as encoded, not our 32-bit expansion.
            return Err(match e {
                Exception::IllegalInstruction(_) if len == 2 => {
                    Exception::IllegalInstruction(self.fetch16(self.pc)? as u64)
                }
                e => e,
            });
        }
        self.regs[0] = 0;
        self.pc = self.next_pc;
        if std::mem::take(&mut self.csr.instret_written) || self.csr.inhibit_instret() {
            return Ok(()); // an instruction that writes minstret doesn't count itself
        }
        self.csr.instret = self.csr.instret.wrapping_add(1);
        Ok(())
    }

    /// Deliver a synchronous exception. Fails if no handler is installed.
    pub fn take_trap(&mut self, e: Exception) -> Result<(), Exception> {
        if self.trap(e.code(), e.tval(), false) {
            Ok(())
        } else {
            Err(e)
        }
    }

    /// The highest-priority interrupt that is pending, enabled and allowed to
    /// preempt the current privilege mode.
    #[inline(always)]
    pub(crate) fn pending_interrupt(&self) -> Option<u64> {
        let pending = self.csr.raw(csr::MIP) & self.csr.raw(csr::MIE);
        if pending == 0 {
            return None;
        }
        let ms = self.status();
        let delegated = self.csr.raw(csr::MIDELEG);
        // A lower privilege level is always interruptible by a higher one;
        // the same level only when its global enable bit is set.
        let m_enabled = self.mode < MODE_MACHINE || ms & csr::MSTATUS_MIE != 0;
        let s_enabled = self.mode < MODE_SUPERVISOR || (self.mode == MODE_SUPERVISOR && ms & csr::MSTATUS_SIE != 0);
        use csr::{IRQ_MEI, IRQ_MSI, IRQ_MTI, IRQ_SEI, IRQ_SSI, IRQ_STI};
        [IRQ_MEI, IRQ_MSI, IRQ_MTI, IRQ_SEI, IRQ_SSI, IRQ_STI].into_iter().find(|&irq| {
            pending >> irq & 1 == 1 && if delegated >> irq & 1 == 1 { s_enabled } else { m_enabled }
        })
    }

    /// Enter a trap handler: S-mode if the cause is delegated and we're not in
    /// M-mode, otherwise M-mode. Returns false if the target has no handler.
    fn trap(&mut self, cause: u64, tval: u64, interrupt: bool) -> bool {
        let deleg = self.csr.raw(if interrupt { csr::MIDELEG } else { csr::MEDELEG });
        let to_s = self.mode <= MODE_SUPERVISOR && deleg >> cause & 1 == 1;
        let (tvec_csr, epc, cause_csr, tval_csr) = if to_s {
            (csr::STVEC, csr::SEPC, csr::SCAUSE, csr::STVAL)
        } else {
            (csr::MTVEC, csr::MEPC, csr::MCAUSE, csr::MTVAL)
        };
        let tvec = self.csr.raw(tvec_csr);
        if tvec == 0 && !interrupt {
            return false;
        }
        self.csr.set_raw(epc, self.pc);
        self.csr.set_raw(cause_csr, cause | (interrupt as u64) << 63);
        self.csr.set_raw(tval_csr, tval);

        let ms = self.status();
        let ms = if to_s {
            let sie = (ms & csr::MSTATUS_SIE) >> 1;
            (ms & !(csr::MSTATUS_SIE | csr::MSTATUS_SPIE | csr::MSTATUS_SPP))
                | sie << 5
                | (self.mode as u64 & 1) << 8
        } else {
            let mie = (ms & csr::MSTATUS_MIE) >> 3;
            (ms & !(csr::MSTATUS_MIE | csr::MSTATUS_MPIE | csr::MSTATUS_MPP)) | mie << 7 | (self.mode as u64) << 11
        };
        self.csr.set_raw(csr::MSTATUS, ms);
        self.mode = if to_s { MODE_SUPERVISOR } else { MODE_MACHINE };
        self.update_paging();

        // Vectored mode (tvec[0] = 1) only applies to interrupts.
        let base = tvec & !3;
        self.pc = if interrupt && tvec & 1 == 1 { base + 4 * cause } else { base };
        true
    }

    // Forced: the JIT calls this too, and an outlined copy costs the
    // interpreter loop a quarter of its speed.
    #[inline(always)]
    pub(crate) fn execute(&mut self, inst: u32, len: u64) -> Result<(), Exception> {
        let illegal = Exception::IllegalInstruction(inst as u64);
        let opcode = inst & 0x7f;
        let rd = ((inst >> 7) & 0x1f) as usize;
        let rs1 = ((inst >> 15) & 0x1f) as usize;
        let rs2 = ((inst >> 20) & 0x1f) as usize;
        let f3 = (inst >> 12) & 7;
        let f7 = inst >> 25;
        let a = self.regs[rs1];
        let b = self.regs[rs2];
        let pc = self.pc;

        match opcode {
            // LUI
            0x37 => self.regs[rd] = imm_u(inst),
            // AUIPC
            0x17 => self.regs[rd] = pc.wrapping_add(imm_u(inst)),
            // JAL
            0x6f => {
                self.regs[rd] = pc.wrapping_add(len);
                self.next_pc = pc.wrapping_add(imm_j(inst));
            }
            // JALR
            0x67 => {
                let target = a.wrapping_add(imm_i(inst)) & !1;
                self.regs[rd] = pc.wrapping_add(len);
                self.next_pc = target;
            }
            // BRANCH
            0x63 => {
                let taken = match f3 {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i64) < (b as i64),
                    5 => (a as i64) >= (b as i64),
                    6 => a < b,
                    7 => a >= b,
                    _ => return Err(illegal),
                };
                if taken {
                    self.next_pc = pc.wrapping_add(imm_b(inst));
                }
            }
            // LOAD
            0x03 => {
                let addr = a.wrapping_add(imm_i(inst));
                self.regs[rd] = match f3 {
                    0 => self.read(addr, 1)? as i8 as i64 as u64,
                    1 => self.read(addr, 2)? as i16 as i64 as u64,
                    2 => self.read(addr, 4)? as i32 as i64 as u64,
                    3 => self.read(addr, 8)?,
                    4 => self.read(addr, 1)?,
                    5 => self.read(addr, 2)?,
                    6 => self.read(addr, 4)?,
                    _ => return Err(illegal),
                };
            }
            // STORE
            0x23 => {
                let addr = a.wrapping_add(imm_s(inst));
                let size = match f3 {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 8,
                    _ => return Err(illegal),
                };
                self.write(addr, size, b)?;
            }
            // OP-IMM
            0x13 => {
                let imm = imm_i(inst);
                let shamt = (inst >> 20) & 0x3f;
                self.regs[rd] = match f3 {
                    0 => a.wrapping_add(imm),
                    1 => a << shamt,
                    2 => ((a as i64) < (imm as i64)) as u64,
                    3 => (a < imm) as u64,
                    4 => a ^ imm,
                    5 if inst >> 30 & 1 == 1 => ((a as i64) >> shamt) as u64,
                    5 => a >> shamt,
                    6 => a | imm,
                    _ => a & imm,
                };
            }
            // OP-IMM-32
            0x1b => {
                let a32 = a as u32;
                let shamt = (inst >> 20) & 0x1f;
                self.regs[rd] = match f3 {
                    0 => sext32(a.wrapping_add(imm_i(inst)) as u32),
                    1 => sext32(a32 << shamt),
                    5 if inst >> 30 & 1 == 1 => ((a32 as i32) >> shamt) as i64 as u64,
                    5 => sext32(a32 >> shamt),
                    _ => return Err(illegal),
                };
            }
            // OP (RV64I + M)
            0x33 => {
                self.regs[rd] = if f7 == 1 {
                    match f3 {
                        0 => a.wrapping_mul(b),
                        1 => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
                        2 => (((a as i64 as i128) * (b as i128)) >> 64) as u64,
                        3 => (((a as u128) * (b as u128)) >> 64) as u64,
                        4 if b == 0 => u64::MAX,
                        4 => (a as i64).wrapping_div(b as i64) as u64,
                        5 if b == 0 => u64::MAX,
                        5 => a / b,
                        6 if b == 0 => a,
                        6 => (a as i64).wrapping_rem(b as i64) as u64,
                        _ if b == 0 => a,
                        _ => a % b,
                    }
                } else {
                    match (f3, f7) {
                        (0, 0x00) => a.wrapping_add(b),
                        (0, 0x20) => a.wrapping_sub(b),
                        (1, 0x00) => a << (b & 63),
                        (2, 0x00) => ((a as i64) < (b as i64)) as u64,
                        (3, 0x00) => (a < b) as u64,
                        (4, 0x00) => a ^ b,
                        (5, 0x00) => a >> (b & 63),
                        (5, 0x20) => ((a as i64) >> (b & 63)) as u64,
                        (6, 0x00) => a | b,
                        (7, 0x00) => a & b,
                        _ => return Err(illegal),
                    }
                };
            }
            // OP-32 (RV64I + M word ops)
            0x3b => {
                let (a32, b32) = (a as u32, b as u32);
                self.regs[rd] = if f7 == 1 {
                    match f3 {
                        0 => sext32(a32.wrapping_mul(b32)),
                        4 if b32 == 0 => u64::MAX,
                        4 => sext32((a32 as i32).wrapping_div(b32 as i32) as u32),
                        5 if b32 == 0 => u64::MAX,
                        5 => sext32(a32 / b32),
                        6 if b32 == 0 => sext32(a32),
                        6 => sext32((a32 as i32).wrapping_rem(b32 as i32) as u32),
                        7 if b32 == 0 => sext32(a32),
                        7 => sext32(a32 % b32),
                        _ => return Err(illegal),
                    }
                } else {
                    match (f3, f7) {
                        (0, 0x00) => sext32(a32.wrapping_add(b32)),
                        (0, 0x20) => sext32(a32.wrapping_sub(b32)),
                        (1, 0x00) => sext32(a32 << (b32 & 31)),
                        (5, 0x00) => sext32(a32 >> (b32 & 31)),
                        (5, 0x20) => ((a32 as i32) >> (b32 & 31)) as i64 as u64,
                        _ => return Err(illegal),
                    }
                };
            }
            // LOAD-FP / STORE-FP / FMADD..FNMADD / OP-FP
            0x07 | 0x27 | 0x43 | 0x47 | 0x4b | 0x4f | 0x53 => self.float(inst, rd, a)?,
            // FENCE / FENCE.I: single hart, no caches => nothing to do.
            0x0f => {}
            // AMO (A extension)
            0x2f => self.amo(inst, rd, a, b)?,
            // SYSTEM
            0x73 => self.system(inst, rd, rs1, f3, a)?,
            _ => return Err(illegal),
        }
        Ok(())
    }

    /// Read an FP register as `f`. An improperly boxed single reads as NaN.
    #[inline(always)]
    fn fget(&self, f: Fmt, r: usize) -> u64 {
        let v = self.fregs[r];
        if f == F64 {
            v
        } else if v >> 32 == 0xffff_ffff {
            v & 0xffff_ffff
        } else {
            F32.nan()
        }
    }

    #[inline(always)]
    fn fset(&mut self, f: Fmt, r: usize, v: u64) {
        self.fregs[r] = if f == F64 { v } else { v | 0xffff_ffff << 32 };
    }

    /// The F and D extensions.
    fn float(&mut self, inst: u32, rd: usize, a: u64) -> Result<(), Exception> {
        let illegal = Exception::IllegalInstruction(inst as u64);
        if self.status() & csr::MSTATUS_FS == 0 {
            return Err(illegal);
        }
        let (rs1, rs2) = (((inst >> 15) & 0x1f) as usize, ((inst >> 20) & 0x1f) as usize);
        let f3 = (inst >> 12) & 7;
        let opcode = inst & 0x7f;

        if opcode == 0x07 || opcode == 0x27 {
            let (f, size) = match f3 {
                2 => (F32, 4),
                3 => (F64, 8),
                _ => return Err(illegal),
            };
            if opcode == 0x27 {
                // Stores move raw bits, boxed or not.
                return self.write(a.wrapping_add(imm_s(inst)), size, self.fregs[rs2]);
            }
            let v = self.read(a.wrapping_add(imm_i(inst)), size)?;
            self.fset(f, rd, v);
            self.csr.set_raw(csr::MSTATUS, self.status() | csr::MSTATUS_FS);
            return Ok(());
        }

        let f = match (inst >> 25) & 3 {
            0 => F32,
            1 => F64,
            _ => return Err(illegal), // Zfh / Q
        };
        let fcsr = self.csr.raw(csr::FCSR);
        let mut flags = fcsr as u32 & 0x1f;
        let round = || Round::from_bits(if f3 == 7 { (fcsr >> 5) as u32 & 7 } else { f3 }).ok_or(illegal);
        let (x, y) = (self.fget(f, rs1), self.fget(f, rs2));
        let sign = 1u64 << if f == F64 { 63 } else { 31 };

        if opcode != 0x53 {
            // FMADD, FMSUB, FNMSUB, FNMADD
            let z = self.fget(f, (inst >> 27) as usize);
            let (negate_product, negate_addend) = match opcode {
                0x43 => (0, 0),
                0x47 => (0, sign),
                0x4b => (sign, 0),
                _ => (sign, sign),
            };
            let r = fpu::fma(f, x ^ negate_product, y, z ^ negate_addend, round()?, &mut flags);
            self.fset(f, rd, r);
        } else {
            let mut to_x = None; // result for an integer register instead
            let mut to_f = 0;
            match (inst >> 27, rs2, f3) {
                (0x00, ..) => to_f = fpu::add(f, x, y, round()?, &mut flags),
                (0x01, ..) => to_f = fpu::sub(f, x, y, round()?, &mut flags),
                (0x02, ..) => to_f = fpu::mul(f, x, y, round()?, &mut flags),
                (0x03, ..) => to_f = fpu::div(f, x, y, round()?, &mut flags),
                (0x0b, 0, _) => to_f = fpu::sqrt(f, x, round()?, &mut flags),
                // FSGNJ, FSGNJN, FSGNJX
                (0x04, _, 0) => to_f = x & !sign | y & sign,
                (0x04, _, 1) => to_f = x & !sign | !y & sign,
                (0x04, _, 2) => to_f = x ^ y & sign,
                (0x05, _, 0 | 1) => to_f = fpu::min_max(f, x, y, f3 == 1, &mut flags),
                // FCVT.S.D, FCVT.D.S: rs2 names the source format
                (0x08, 0 | 1, _) => {
                    let from = if rs2 == 0 { F32 } else { F64 };
                    if from == f {
                        return Err(illegal);
                    }
                    to_f = fpu::convert(from, f, self.fget(from, rs1), round()?, &mut flags);
                }
                // FLE, FLT, FEQ
                (0x14, _, 0) => to_x = Some(fpu::less(f, x, y, true, &mut flags) as u64),
                (0x14, _, 1) => to_x = Some(fpu::less(f, x, y, false, &mut flags) as u64),
                (0x14, _, 2) => to_x = Some(fpu::eq(f, x, y, &mut flags) as u64),
                // FCVT.{W,WU,L,LU}.fmt and back
                (0x18, 0..=3, _) => {
                    let bits = if rs2 & 2 == 0 { 32 } else { 64 };
                    to_x = Some(fpu::to_int(f, x, bits, rs2 & 1 == 0, round()?, &mut flags));
                }
                (0x1a, 0..=3, _) => {
                    let v = match rs2 {
                        0 => a as i32 as i64 as u64,
                        1 => a as u32 as u64,
                        _ => a,
                    };
                    let negative = rs2 & 1 == 0 && (v as i64) < 0;
                    let magnitude = if negative { v.wrapping_neg() } else { v };
                    to_f = fpu::from_int(f, negative, magnitude, round()?, &mut flags);
                }
                // FMV.X.fmt (raw bits), FCLASS, FMV.fmt.X
                (0x1c, 0, 0) => {
                    let raw = self.fregs[rs1];
                    to_x = Some(if f == F64 { raw } else { sext32(raw as u32) });
                }
                (0x1c, 0, 1) => to_x = Some(fpu::classify(f, x)),
                (0x1e, 0, 0) => to_f = if f == F64 { a } else { a & 0xffff_ffff },
                _ => return Err(illegal),
            }
            match to_x {
                Some(v) => self.regs[rd] = v,
                None => self.fset(f, rd, to_f),
            }
        }
        self.csr.set_raw(csr::FCSR, fcsr & !0x1f | flags as u64);
        self.csr.set_raw(csr::MSTATUS, self.status() | csr::MSTATUS_FS);
        Ok(())
    }

    fn amo(&mut self, inst: u32, rd: usize, addr: u64, src: u64) -> Result<(), Exception> {
        let f5 = inst >> 27;
        let size: u8 = match (inst >> 12) & 7 {
            2 => 4,
            3 => 8,
            _ => return Err(Exception::IllegalInstruction(inst as u64)),
        };
        let is_lr = f5 == 0x02;
        if addr % size as u64 != 0 {
            return Err(if is_lr {
                Exception::LoadAddressMisaligned(addr)
            } else {
                Exception::StoreAddressMisaligned(addr)
            });
        }
        let widen = |v: u64| if size == 4 { sext32(v as u32) } else { v };
        // Aligned, so it can't straddle a page: translate once. AMOs and SC
        // need write permission and report store faults; LR is a load.
        let access = if is_lr { Access::Load } else { Access::Store };
        let va = addr;
        let addr = self.translate(va, access)?;

        match f5 {
            0x02 => {
                // LR
                let v = self.bus.load(addr, size).map_err(|_| access.access_fault(va))?;
                self.reservation = Some(addr);
                self.regs[rd] = widen(v);
                return Ok(());
            }
            0x03 => {
                // SC
                let ok = self.reservation == Some(addr);
                if ok {
                    self.bus.store(addr, size, src).map_err(|_| access.access_fault(va))?;
                }
                self.reservation = None;
                self.regs[rd] = (!ok) as u64;
                return Ok(());
            }
            _ => {}
        }

        let old = widen(
            self.bus
                .load(addr, size)
                .map_err(|_| access.access_fault(va))?,
        );
        let s = widen(src);
        let new = match f5 {
            0x01 => s,                                        // AMOSWAP
            0x00 => old.wrapping_add(s),                      // AMOADD
            0x04 => old ^ s,                                  // AMOXOR
            0x0c => old & s,                                  // AMOAND
            0x08 => old | s,                                  // AMOOR
            0x10 => (old as i64).min(s as i64) as u64,        // AMOMIN
            0x14 => (old as i64).max(s as i64) as u64,        // AMOMAX
            0x18 => old.min(s),                               // AMOMINU
            0x1c => old.max(s),                               // AMOMAXU
            _ => return Err(Exception::IllegalInstruction(inst as u64)),
        };
        self.bus.store(addr, size, new).map_err(|_| access.access_fault(va))?;
        self.regs[rd] = old;
        Ok(())
    }

    fn csr_accessible(&self, addr: u16, writes: bool) -> bool {
        if !Csr::exists(addr) || self.mode < Csr::required_mode(addr) {
            return false;
        }
        if writes && Csr::is_read_only(addr) {
            return false;
        }
        // The FP CSRs don't exist while the FPU is off.
        if addr <= csr::FCSR && self.status() & csr::MSTATUS_FS == 0 {
            return false;
        }
        // Sstc: S-mode may touch stimecmp only if M-mode enabled it and the time counter.
        if addr == csr::STIMECMP
            && self.mode == MODE_SUPERVISOR
            && (!self.csr.sstc() || self.csr.raw(csr::MCOUNTEREN) & 0b10 == 0)
        {
            return false;
        }
        // mstatus.TVM traps S-mode satp accesses (so a hypervisor-ish M-mode can emulate them).
        if addr == csr::SATP && self.mode == MODE_SUPERVISOR && self.status() & csr::MSTATUS_TVM != 0 {
            return false;
        }
        // Counters (cycle, time, instret, hpmcounterN): S needs mcounteren, U needs both.
        if (csr::CYCLE..=0xc1f).contains(&addr) {
            let bit = addr - csr::CYCLE;
            if self.mode < MODE_MACHINE && self.csr.raw(csr::MCOUNTEREN) >> bit & 1 == 0 {
                return false;
            }
            if self.mode == MODE_USER && self.csr.raw(csr::SCOUNTEREN) >> bit & 1 == 0 {
                return false;
            }
        }
        true
    }

    #[inline(always)]
    fn status(&self) -> u64 {
        self.csr.raw(csr::MSTATUS)
    }

    fn system(&mut self, inst: u32, rd: usize, rs1: usize, f3: u32, a: u64) -> Result<(), Exception> {
        let illegal = Exception::IllegalInstruction(inst as u64);
        if f3 == 0 {
            match inst {
                0x0000_0073 => {
                    return Err(match self.mode {
                        MODE_USER => Exception::EnvironmentCallFromU,
                        MODE_SUPERVISOR => Exception::EnvironmentCallFromS,
                        _ => Exception::EnvironmentCallFromM,
                    })
                }
                0x0010_0073 => return Err(Exception::Breakpoint(self.pc)),
                0x3020_0073 => {
                    // MRET
                    if self.mode != MODE_MACHINE {
                        return Err(illegal);
                    }
                    let ms = self.status();
                    let mpp = (ms & csr::MSTATUS_MPP) >> 11;
                    let mpie = (ms & csr::MSTATUS_MPIE) >> 7;
                    let mut ms = (ms & !(csr::MSTATUS_MIE | csr::MSTATUS_MPP)) | mpie << 3 | csr::MSTATUS_MPIE;
                    if mpp != MODE_MACHINE as u64 {
                        ms &= !csr::MSTATUS_MPRV;
                    }
                    self.csr.set_raw(csr::MSTATUS, ms);
                    self.mode = mpp as u8;
                    self.update_paging();
                    self.next_pc = self.csr.raw(csr::MEPC);
                }
                0x1020_0073 => {
                    // SRET
                    let ms = self.status();
                    if self.mode == MODE_USER || (self.mode == MODE_SUPERVISOR && ms & csr::MSTATUS_TSR != 0) {
                        return Err(illegal);
                    }
                    let spp = (ms & csr::MSTATUS_SPP) >> 8;
                    let spie = (ms & csr::MSTATUS_SPIE) >> 5;
                    let ms = (ms & !(csr::MSTATUS_SIE | csr::MSTATUS_SPP | csr::MSTATUS_MPRV))
                        | spie << 1
                        | csr::MSTATUS_SPIE;
                    self.csr.set_raw(csr::MSTATUS, ms);
                    self.mode = spp as u8;
                    self.update_paging();
                    self.next_pc = self.csr.raw(csr::SEPC);
                }
                0x1050_0073 => {
                    // WFI: illegal from U, and from S when mstatus.TW is set.
                    if self.mode == MODE_USER
                        || (self.mode == MODE_SUPERVISOR && self.status() & csr::MSTATUS_TW != 0)
                    {
                        return Err(illegal);
                    }
                    // Stall until an interrupt is pending; the host can sleep meanwhile.
                    if self.csr.raw(csr::MIP) & self.csr.raw(csr::MIE) == 0 {
                        self.wfi = true;
                    }
                }
                _ if inst >> 25 == 0x09 && (inst >> 7) & 0x1f == 0 => {
                    // SFENCE.VMA rs1: one address, or everything if x0 (ASIDs are ignored).
                    if self.mode == MODE_USER
                        || !csr::VM_SUPPORTED
                        || (self.mode == MODE_SUPERVISOR && self.status() & csr::MSTATUS_TVM != 0)
                    {
                        return Err(illegal);
                    }
                    if rs1 != 0 {
                        self.flush_address(a);
                    } else {
                        self.flush_translations();
                    }
                }
                _ => return Err(illegal),
            }
            return Ok(());
        }

        // Zicsr
        let addr = (inst >> 20) as u16;
        let src = if f3 & 4 != 0 { rs1 as u64 } else { a };
        // CSRRS/CSRRC with rs1 = x0 only read.
        let writes = f3 & 3 == 1 || rs1 != 0;
        if !self.csr_accessible(addr, writes) {
            return Err(Exception::IllegalInstruction(inst as u64));
        }
        // `time` is the CLINT's mtime; everything else lives in the CSR file.
        let old = if addr == csr::TIME { self.bus.clint.mtime } else { self.csr.read(addr) };
        let new = match f3 & 3 {
            1 => Some(src),                                   // CSRRW(I)
            2 => (rs1 != 0).then_some(old | src),             // CSRRS(I)
            3 => (rs1 != 0).then_some(old & !src),            // CSRRC(I)
            _ => return Err(Exception::IllegalInstruction(inst as u64)),
        };
        if let Some(v) = new {
            self.csr.write(addr, v);
            if addr <= csr::FCSR {
                self.csr.set_raw(csr::MSTATUS, self.status() | csr::MSTATUS_FS);
            }
            if addr == csr::SATP {
                self.flush_translations(); // new address space (we don't track ASIDs)
            }
            if matches!(addr, csr::SATP | csr::MSTATUS | csr::SSTATUS) {
                self.update_paging();
            }
            if matches!(addr, csr::STIMECMP | csr::MENVCFG) {
                self.bus.attention = true; // re-evaluate STIP
            }
        }
        self.regs[rd] = old;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run raw 32-bit instructions placed at DRAM_BASE.
    fn run(program: &[u32]) -> Cpu {
        let mut cpu = Cpu::new(Bus::new(1 << 16));
        for (n, inst) in program.iter().enumerate() {
            cpu.bus.store(DRAM_BASE + 4 * n as u64, 4, *inst as u64).unwrap();
        }
        for _ in program {
            cpu.step().unwrap();
        }
        cpu
    }

    #[test]
    fn addi_and_x0() {
        // addi a0, x0, -5 ; addi x0, x0, 7
        let cpu = run(&[0xffb0_0513, 0x0070_0013]);
        assert_eq!(cpu.regs[10] as i64, -5);
        assert_eq!(cpu.regs[0], 0);
    }

    #[test]
    fn division_edge_cases() {
        // li a0,7 ; li a1,0 ; div a2,a0,a1 ; rem a3,a0,a1
        let cpu = run(&[0x0070_0513, 0x0000_0593, 0x02b5_4633, 0x02b5_66b3]);
        assert_eq!(cpu.regs[12], u64::MAX);
        assert_eq!(cpu.regs[13], 7);
    }

    #[test]
    fn mulh_signed() {
        // li a0,-1 ; li a1,-1 ; mulh a2,a0,a1  => high bits of 1 = 0
        let cpu = run(&[0xfff0_0513, 0xfff0_0593, 0x02b5_1633]);
        assert_eq!(cpu.regs[12], 0);
    }

    #[test]
    fn branch_backwards() {
        // li a0,3 ; loop: addi a0,a0,-1 ; bnez a0,loop
        let mut cpu = Cpu::new(Bus::new(1 << 16));
        for (n, inst) in [0x0030_0513u32, 0xfff5_0513, 0xfe05_1ee3].iter().enumerate() {
            cpu.bus.store(DRAM_BASE + 4 * n as u64, 4, *inst as u64).unwrap();
        }
        for _ in 0..7 {
            cpu.step().unwrap();
        }
        assert_eq!(cpu.regs[10], 0);
        assert_eq!(cpu.pc, DRAM_BASE + 12);
    }
}
