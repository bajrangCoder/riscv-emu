//! Device drivers for the QEMU `virt` machine: NS16550A UART, PLIC, CLINT and
//! the SiFive test finisher. All plain MMIO.

use core::fmt;
use core::ptr::{read_volatile, write_volatile};

const UART: usize = 0x1000_0000;
const PLIC: usize = 0x0c00_0000;
const CLINT: usize = 0x0200_0000;
const TEST_FINISHER: usize = 0x10_0000;

pub const UART_IRQ: u32 = 10;
pub const TIMEBASE_HZ: u64 = 10_000_000;

unsafe fn r8(a: usize) -> u8 {
    read_volatile(a as *const u8)
}
unsafe fn w8(a: usize, v: u8) {
    write_volatile(a as *mut u8, v)
}
unsafe fn r32(a: usize) -> u32 {
    read_volatile(a as *const u32)
}
unsafe fn w32(a: usize, v: u32) {
    write_volatile(a as *mut u32, v)
}

// ---- UART -------------------------------------------------------------------

pub fn uart_init() {
    unsafe {
        w8(UART + 3, 0x03); // LCR: 8 data bits, no parity, 1 stop bit
        w8(UART + 2, 0x07); // FCR: enable + clear FIFOs
        w8(UART + 1, 0x01); // IER: interrupt on received data
    }
}

/// Blocking write of one byte (the kernel prints with interrupts off).
pub fn putc(c: u8) {
    unsafe {
        if c == b'\n' {
            putc(b'\r');
        }
        while r8(UART + 5) & 0x20 == 0 {}
        w8(UART, c);
    }
}

pub fn getc() -> Option<u8> {
    unsafe { (r8(UART + 5) & 1 != 0).then(|| r8(UART)) }
}

pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        s.bytes().for_each(putc);
        Ok(())
    }
}

// ---- PLIC (context 0 = hart 0 M-mode) ----------------------------------------

pub fn plic_init() {
    unsafe {
        w32(PLIC + 4 * UART_IRQ as usize, 1); // priority
        w32(PLIC + 0x2000, 1 << UART_IRQ); // enable for context 0
        w32(PLIC + 0x20_0000, 0); // threshold
    }
}

pub fn plic_claim() -> u32 {
    unsafe { r32(PLIC + 0x20_0004) }
}

pub fn plic_complete(irq: u32) {
    unsafe { w32(PLIC + 0x20_0004, irq) }
}

// ---- CLINT --------------------------------------------------------------------

pub fn mtime() -> u64 {
    unsafe { read_volatile((CLINT + 0xbff8) as *const u64) }
}

pub fn set_timer(at: u64) {
    unsafe { write_volatile((CLINT + 0x4000) as *mut u64, at) }
}

pub fn ms_to_ticks(ms: u64) -> u64 {
    ms * (TIMEBASE_HZ / 1000)
}

pub fn ticks_to_ms(ticks: u64) -> u64 {
    ticks / (TIMEBASE_HZ / 1000)
}

// ---- power ----------------------------------------------------------------------

pub fn poweroff(code: u32) -> ! {
    let v = if code == 0 { 0x5555 } else { code << 16 | 0x3333 };
    unsafe { w32(TEST_FINISHER, v) };
    loop {
        core::hint::spin_loop();
    }
}
