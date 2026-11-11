use std::fmt;

/// Synchronous exceptions. The payload is the value that goes into `mtval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exception {
    InstructionAddressMisaligned(u64),
    InstructionAccessFault(u64),
    IllegalInstruction(u64),
    Breakpoint(u64),
    LoadAddressMisaligned(u64),
    LoadAccessFault(u64),
    StoreAddressMisaligned(u64),
    StoreAccessFault(u64),
    EnvironmentCallFromU,
    EnvironmentCallFromS,
    EnvironmentCallFromM,
}

impl Exception {
    /// The `mcause` exception code.
    pub fn code(self) -> u64 {
        use Exception::*;
        match self {
            InstructionAddressMisaligned(_) => 0,
            InstructionAccessFault(_) => 1,
            IllegalInstruction(_) => 2,
            Breakpoint(_) => 3,
            LoadAddressMisaligned(_) => 4,
            LoadAccessFault(_) => 5,
            StoreAddressMisaligned(_) => 6,
            StoreAccessFault(_) => 7,
            EnvironmentCallFromU => 8,
            EnvironmentCallFromS => 9,
            EnvironmentCallFromM => 11,
        }
    }

    /// The `mtval` value.
    pub fn tval(self) -> u64 {
        use Exception::*;
        match self {
            InstructionAddressMisaligned(v)
            | InstructionAccessFault(v)
            | IllegalInstruction(v)
            | Breakpoint(v)
            | LoadAddressMisaligned(v)
            | LoadAccessFault(v)
            | StoreAddressMisaligned(v)
            | StoreAccessFault(v) => v,
            _ => 0,
        }
    }
}

impl fmt::Display for Exception {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use Exception::*;
        match *self {
            InstructionAddressMisaligned(a) => write!(f, "instruction address misaligned ({a:#x})"),
            InstructionAccessFault(a) => write!(f, "instruction access fault ({a:#x})"),
            IllegalInstruction(i) => write!(f, "illegal instruction ({i:#x})"),
            Breakpoint(a) => write!(f, "breakpoint ({a:#x})"),
            LoadAddressMisaligned(a) => write!(f, "load address misaligned ({a:#x})"),
            LoadAccessFault(a) => write!(f, "load access fault ({a:#x})"),
            StoreAddressMisaligned(a) => write!(f, "store address misaligned ({a:#x})"),
            StoreAccessFault(a) => write!(f, "store access fault ({a:#x})"),
            EnvironmentCallFromU => write!(f, "ecall from U-mode"),
            EnvironmentCallFromS => write!(f, "ecall from S-mode"),
            EnvironmentCallFromM => write!(f, "ecall from M-mode"),
        }
    }
}
