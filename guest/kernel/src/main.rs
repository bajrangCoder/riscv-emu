//! A tiny preemptive kernel for riscv-emu (and QEMU virt).
//!
//! - The kernel runs in M-mode; tasks run in U-mode (the idle task in M-mode,
//!   because WFI is illegal in U-mode).
//! - The CLINT timer preempts tasks every 10 ms (round robin).
//! - UART input arrives through the PLIC and wakes whoever is blocked in read().
//! - Tasks talk to the kernel with `ecall` (see `sched::syscall`).

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;

/// Kernel console output (direct UART, used from M-mode).
macro_rules! kprintln {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::dev::Console, $($arg)*);
    }};
}

/// User-space output (goes through the write syscall).
macro_rules! uprint {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::user::Out, $($arg)*);
    }};
}
macro_rules! uprintln {
    () => { uprint!("\n") };
    ($($arg:tt)*) => {{ uprint!($($arg)*); uprint!("\n"); }};
}

mod dev;
mod sched;
mod user;
mod vm;

global_asm!(include_str!("entry.S"));

extern "C" {
    fn trap_entry();
}

#[no_mangle]
extern "C" fn kmain() -> ! {
    kprintln!("\n\x1b[1;36m[kernel]\x1b[0m booting on hart {}", csrr_mhartid());

    unsafe {
        asm!("csrw mtvec, {}", in(reg) trap_entry as *const () as usize);
        // PMP: let U-mode access all memory (no PMP entry means no access on
        // real hardware and QEMU; our emulator doesn't implement PMP).
        asm!("csrw pmpaddr0, {}", in(reg) u64::MAX >> 10);
        asm!("csrw pmpcfg0, {}", in(reg) 0x1f); // NAPOT, R|W|X
                                                // Let U-mode read cycle, time and instret. With S-mode present, U-mode
                                                // needs the bit in both mcounteren and scounteren.
        asm!("csrw mcounteren, {}", in(reg) 0b111);
        asm!("csrw scounteren, {}", in(reg) 0b111);
        // All traps stay in M-mode.
        asm!("csrw medeleg, zero", "csrw mideleg, zero");
    }

    vm::check_image_fits();
    dev::uart_init();
    dev::plic_init();
    kprintln!("\x1b[1;36m[kernel]\x1b[0m uart + plic ready, 10 ms time slice, Sv39 address space per task");

    sched::boot()
}

fn csrr_mhartid() -> u64 {
    let v: u64;
    unsafe { asm!("csrr {}, mhartid", out(reg) v) };
    v
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kprintln!("\x1b[31m[kernel] panic: {info}\x1b[0m");
    dev::poweroff(1)
}
