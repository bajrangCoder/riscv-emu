use crate::ExitReason;

/// SiFive "test" device (QEMU virt `sifive_test`): lets the guest power off
/// and report a pass/fail exit code by writing one 32-bit word.
#[derive(Default)]
pub struct TestFinisher {
    pub exit: Option<ExitReason>,
}

impl TestFinisher {
    /// HTIF exit protocol used by riscv-tests (`tohost` stores).
    pub fn htif_exit(&mut self, value: u64) {
        self.exit = Some(if value == 1 {
            ExitReason::Pass
        } else {
            ExitReason::Fail((value >> 1) as u32)
        });
    }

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
