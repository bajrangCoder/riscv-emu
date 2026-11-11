//! A RISC-V (RV64IMAC) emulator core.
//!
//! The memory map mirrors QEMU's `virt` machine, so the same guest binary
//! runs here and under `qemu-system-riscv64 -machine virt -bios none`:
//!
//! | Address       | Device                                  |
//! |---------------|-----------------------------------------|
//! | `0x0010_0000` | SiFive test finisher (power off / exit) |
//! | `0x1000_0000` | NS16550A UART                           |
//! | `0x8000_0000` | DRAM                                    |

pub mod bus;
pub mod cpu;
pub mod csr;
pub mod decode;
pub mod devices;
pub mod elf;
pub mod trap;

use bus::Bus;
use cpu::Cpu;

/// Why the machine stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitReason {
    /// Guest wrote PASS (0x5555) to the test finisher.
    Pass,
    /// Guest wrote FAIL (0x3333) with an exit code.
    Fail(u32),
    /// Guest requested a reset (0x7777).
    Reset,
    /// The emulator hit a trap that the guest had no handler for.
    Fault(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running,
    Exited(ExitReason),
}

/// UART status reads with no pending input before we call the guest "idle".
const IDLE_POLLS: u32 = 2_000;

pub struct Machine {
    pub cpu: Cpu,
    pub status: Status,
    /// Set when `run` stopped early because the guest is busy-waiting on input.
    pub idle: bool,
}

impl Machine {
    pub fn new(dram_size: usize) -> Self {
        Machine {
            cpu: Cpu::new(Bus::new(dram_size)),
            status: Status::Running,
            idle: false,
        }
    }

    /// Load an ELF file, or a raw binary placed at the start of DRAM.
    pub fn load_image(&mut self, image: &[u8]) -> Result<(), String> {
        let entry = if elf::is_elf(image) {
            self.cpu.bus.tohost = elf::symbol(image, "tohost").unwrap_or(0);
            elf::load(image, &mut self.cpu.bus)?
        } else {
            self.cpu.bus.write_bytes(bus::DRAM_BASE, image)?;
            bus::DRAM_BASE
        };
        self.cpu.pc = entry;
        // Same boot convention as QEMU's reset vector: a0 = hart id, a1 = device tree.
        self.cpu.regs[10] = 0;
        self.cpu.regs[11] = 0;
        Ok(())
    }

    /// Execute a single instruction, handling traps.
    pub fn step(&mut self) {
        if self.status != Status::Running {
            return;
        }
        if let Err(e) = self.cpu.step() {
            if let Err(e) = self.cpu.take_trap(e) {
                let inst = self.cpu.peek_inst();
                self.status = Status::Exited(ExitReason::Fault(format!(
                    "unhandled {e} at pc={:#x} (inst={inst}); no trap handler installed (mtvec=0)",
                    self.cpu.pc
                )));
                return;
            }
        }
        if let Some(reason) = self.cpu.bus.test.exit.take() {
            self.status = Status::Exited(reason);
        }
    }

    /// Run up to `max_steps` instructions. Returns how many ran.
    ///
    /// Stops early if the machine exits or the guest starts spinning on an
    /// empty UART, so the host can sleep instead of burning CPU.
    pub fn run(&mut self, max_steps: u64) -> u64 {
        let mut n = 0;
        while n < max_steps && self.status == Status::Running {
            self.step();
            n += 1;
            if self.cpu.bus.uart.empty_polls >= IDLE_POLLS {
                self.cpu.bus.uart.empty_polls = 0;
                self.idle = true;
                break;
            }
        }
        n
    }

    pub fn push_input(&mut self, bytes: &[u8]) {
        self.cpu.bus.uart.push_input(bytes);
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        self.cpu.bus.uart.take_output()
    }
}
