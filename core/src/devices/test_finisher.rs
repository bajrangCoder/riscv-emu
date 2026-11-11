use crate::ExitReason;

/// SiFive "test" device (QEMU virt `sifive_test`): lets the guest power off
/// and report a pass/fail exit code by writing one 32-bit word.
#[derive(Default)]
pub struct TestFinisher {
    pub exit: Option<ExitReason>,
}

impl TestFinisher {
    pub fn write(&mut self, offset: u64, value: u64) {
        if offset != 0 {
            return;
        }
        self.exit = match value & 0xffff {
            0x5555 => Some(ExitReason::Pass),
            0x3333 => Some(ExitReason::Fail((value >> 16) as u32 & 0xffff)),
            0x7777 => Some(ExitReason::Reset),
            _ => None,
        };
    }
}

/// What the guest asked for through the HTIF `tohost` word (riscv-tests, Spike).
#[derive(Debug, PartialEq, Eq)]
pub enum HtifRequest {
    /// Device 0, command 0, odd payload: exit with `payload >> 1`.
    Exit(u32),
    /// Device 0, command 0, even payload: pointer to a proxied syscall
    /// (`magic_mem[0..4]` = number, fd, buf, len).
    Syscall(u64),
    /// Device 1, command 1: write one character to the console.
    Putchar(u8),
    Unknown(u64),
}

pub fn decode_htif(value: u64) -> HtifRequest {
    let device = value >> 56;
    let command = (value >> 48) & 0xff;
    let payload = value & ((1 << 48) - 1);
    match (device, command) {
        (0, 0) if payload & 1 == 1 => HtifRequest::Exit((payload >> 1) as u32),
        (0, 0) => HtifRequest::Syscall(payload),
        (1, 1) => HtifRequest::Putchar(payload as u8),
        _ => HtifRequest::Unknown(value),
    }
}
