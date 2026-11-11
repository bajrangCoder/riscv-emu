use crate::bus::{Bus, DRAM_BASE};
use crate::csr::{self, Csr};
use crate::decode::{expand_compressed, imm_b, imm_i, imm_j, imm_s, imm_u};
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
    pub pc: u64,
    pub mode: u8,
    pub csr: Csr,
    pub bus: Bus,
    /// LR/SC reservation address.
    reservation: Option<u64>,
    /// PC of the next instruction; jumps and branches overwrite it.
    next_pc: u64,
}

impl Cpu {
    pub fn new(bus: Bus) -> Self {
        Cpu {
            regs: [0; 32],
            pc: DRAM_BASE,
            mode: MODE_MACHINE,
            csr: Csr::new(),
            bus,
            reservation: None,
            next_pc: DRAM_BASE,
        }
    }

    #[inline(always)]
    fn fetch16(&mut self, addr: u64) -> Result<u32, Exception> {
        self.bus
            .load(addr, 2)
            .map(|v| v as u32)
            .map_err(|_| Exception::InstructionAccessFault(addr))
    }

    /// Fetch the instruction at `pc`. Returns (32-bit form, length in bytes).
    #[inline(always)]
    fn fetch(&mut self) -> Result<(u32, u64), Exception> {
        let lo = self.fetch16(self.pc)?;
        if lo & 3 != 3 {
            let inst = expand_compressed(lo as u16).ok_or(Exception::IllegalInstruction(lo as u64))?;
            Ok((inst, 2))
        } else {
            let hi = self.fetch16(self.pc.wrapping_add(2))?;
            Ok((lo | hi << 16, 4))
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

    /// Enter the machine-mode trap handler. Fails if none is installed.
    pub fn take_trap(&mut self, e: Exception) -> Result<(), Exception> {
        let mtvec = self.csr.read(csr::MTVEC);
        if mtvec == 0 {
            return Err(e);
        }
        self.csr.write(csr::MEPC, self.pc);
        self.csr.write(csr::MCAUSE, e.code());
        self.csr.write(csr::MTVAL, e.tval());
        let ms = self.csr.read(csr::MSTATUS);
        let mie = (ms & csr::MSTATUS_MIE) >> 3;
        let ms = (ms & !(csr::MSTATUS_MIE | csr::MSTATUS_MPIE | csr::MSTATUS_MPP))
            | mie << 7
            | (self.mode as u64) << 11;
        self.csr.write(csr::MSTATUS, ms);
        self.mode = MODE_MACHINE;
        self.pc = mtvec & !3; // direct mode (vectored only matters for interrupts)
        Ok(())
    }

    fn execute(&mut self, inst: u32, len: u64) -> Result<(), Exception> {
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
                    0 => self.bus.load(addr, 1)? as i8 as i64 as u64,
                    1 => self.bus.load(addr, 2)? as i16 as i64 as u64,
                    2 => self.bus.load(addr, 4)? as i32 as i64 as u64,
                    3 => self.bus.load(addr, 8)?,
                    4 => self.bus.load(addr, 1)?,
                    5 => self.bus.load(addr, 2)?,
                    6 => self.bus.load(addr, 4)?,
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
                self.bus.store(addr, size, b)?;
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

        match f5 {
            0x02 => {
                // LR
                let v = self.bus.load(addr, size)?;
                self.reservation = Some(addr);
                self.regs[rd] = widen(v);
                return Ok(());
            }
            0x03 => {
                // SC
                let ok = self.reservation == Some(addr);
                if ok {
                    self.bus.store(addr, size, src)?;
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
                .map_err(|_| Exception::StoreAccessFault(addr))?,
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
        self.bus.store(addr, size, new)?;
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
        // User-mode counters (cycle, time, instret, hpmcounterN) are gated by mcounteren.
        if self.mode < MODE_MACHINE && (csr::CYCLE..=0xc1f).contains(&addr) {
            return self.csr.read(csr::MCOUNTEREN) >> (addr - csr::CYCLE) & 1 == 1;
        }
        true
    }

    fn system(&mut self, inst: u32, rd: usize, rs1: usize, f3: u32, a: u64) -> Result<(), Exception> {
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
                        return Err(Exception::IllegalInstruction(inst as u64));
                    }
                    let ms = self.csr.read(csr::MSTATUS);
                    let mpp = (ms & csr::MSTATUS_MPP) >> 11;
                    let mpie = (ms & csr::MSTATUS_MPIE) >> 7;
                    let ms = (ms & !(csr::MSTATUS_MIE | csr::MSTATUS_MPP)) | mpie << 3 | csr::MSTATUS_MPIE;
                    self.csr.write(csr::MSTATUS, ms);
                    self.mode = mpp as u8;
                    self.next_pc = self.csr.read(csr::MEPC);
                }
                0x1050_0073 => {} // WFI: no interrupts yet, so treat as a hint
                _ if inst >> 25 == 0x09 => {} // SFENCE.VMA: no TLB yet
                _ => return Err(Exception::IllegalInstruction(inst as u64)),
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
        let old = self.csr.read(addr);
        let new = match f3 & 3 {
            1 => Some(src),                                   // CSRRW(I)
            2 => (rs1 != 0).then_some(old | src),             // CSRRS(I)
            3 => (rs1 != 0).then_some(old & !src),            // CSRRC(I)
            _ => return Err(Exception::IllegalInstruction(inst as u64)),
        };
        if let Some(v) = new {
            self.csr.write(addr, v);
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
