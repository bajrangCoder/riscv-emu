//! A tiny bare-metal RISC-V program: boot banner plus a mini shell.
//! Runs on riscv-emu and on `qemu-system-riscv64 -machine virt -bios none`.

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

// ---- boot ------------------------------------------------------------------

global_asm!(
    r#"
    .section .text.init
    .globl _start
_start:
    la   sp, _stack_top
    la   t0, _bss_start
    la   t1, _bss_end
1:  bgeu t0, t1, 2f
    sd   zero, 0(t0)
    addi t0, t0, 8
    j    1b
2:  call kmain
3:  j    3b
"#
);

// ---- devices ---------------------------------------------------------------

const UART: *mut u8 = 0x1000_0000 as *mut u8;
const TEST_FINISHER: *mut u32 = 0x10_0000 as *mut u32;

fn putc(c: u8) {
    unsafe {
        while read_volatile(UART.add(5)) & 0x20 == 0 {} // wait for THR empty
        write_volatile(UART, c);
    }
}

fn getc() -> u8 {
    unsafe {
        while read_volatile(UART.add(5)) & 0x01 == 0 {} // wait for data ready
        read_volatile(UART)
    }
}

fn poweroff(code: u32) -> ! {
    let v = if code == 0 { 0x5555 } else { code << 16 | 0x3333 };
    unsafe { write_volatile(TEST_FINISHER, v) };
    loop {
        core::hint::spin_loop();
    }
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

macro_rules! print {
    ($($arg:tt)*) => {{ let _ = write!(Console, $($arg)*); }};
}
macro_rules! println {
    () => { print!("\n") };
    ($($arg:tt)*) => {{ print!($($arg)*); print!("\n"); }};
}

macro_rules! csrr {
    ($csr:literal) => {{
        let v: u64;
        unsafe { asm!(concat!("csrr {0}, ", $csr), out(reg) v) };
        v
    }};
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("\x1b[31mpanic: {info}\x1b[0m");
    poweroff(1)
}

// ---- shell -----------------------------------------------------------------

#[no_mangle]
extern "C" fn kmain() -> ! {
    println!();
    println!("  \x1b[38;2;86;212;221m█▀█ █ █ █▀▀ █ █\x1b[0m   \x1b[1mhello from RISC-V\x1b[0m");
    println!("  \x1b[38;2;126;231;135m█▀▄ ▀▄▀ █▄█ ▀▀█\x1b[0m   \x1b[2mbare-metal Rust, no OS underneath\x1b[0m");
    println!();
    info();
    println!("\n  Type \x1b[1mhelp\x1b[0m for commands.\n");

    let mut line = [0u8; 128];
    loop {
        print!("\x1b[32mrv64\x1b[0m> ");
        let len = read_line(&mut line);
        let cmd = core::str::from_utf8(&line[..len]).unwrap_or("").trim();
        run_command(cmd);
    }
}

fn read_line(buf: &mut [u8]) -> usize {
    let mut len = 0;
    loop {
        match getc() {
            b'\r' | b'\n' => {
                println!();
                return len;
            }
            0x7f | 0x08 => {
                if len > 0 {
                    len -= 1;
                    print!("\x08 \x08");
                }
            }
            c if (0x20..0x7f).contains(&c) && len < buf.len() => {
                buf[len] = c;
                len += 1;
                putc(c);
            }
            _ => {}
        }
    }
}

fn run_command(line: &str) {
    let mut parts = line.split_whitespace();
    let Some(cmd) = parts.next() else { return };
    let arg = parts.next();
    let num = |default: u64| arg.and_then(|a| a.parse::<u64>().ok()).unwrap_or(default);

    match cmd {
        "help" => {
            println!("  help            this list");
            println!("  info            CPU information (from CSRs)");
            println!("  fib [n]         Fibonacci numbers up to n (max 93)");
            println!("  primes [n]      primes below n (uses div/rem: M extension)");
            println!("  mandel [cols]   true-colour Mandelbrot (fixed-point math)");
            println!("  atomics         exercise the A extension");
            println!("  echo <text>     print text");
            println!("  clear           clear the screen");
            println!("  panic           trigger a Rust panic");
            println!("  poweroff        exit via the test finisher");
        }
        "info" => info(),
        "fib" => fib(num(20).min(93)),
        "primes" => primes(num(100).min(10_000_000)),
        "mandel" => mandel(num(64)),
        "atomics" => atomics(),
        "echo" => {
            let rest = line.trim_start_matches("echo").trim_start();
            println!("{rest}");
        }
        "clear" => print!("\x1b[2J\x1b[H"),
        "panic" => panic!("you asked for it"),
        "poweroff" | "exit" => {
            println!("bye!");
            poweroff(0)
        }
        other => println!("unknown command: {other}"),
    }
}

fn info() {
    let misa = csrr!("misa");
    let xlen = 16 << (misa >> 62);
    print!("  isa      : rv{xlen}");
    for i in 0..26 {
        if misa >> i & 1 == 1 {
            print!("{}", (b'a' + i as u8) as char);
        }
    }
    println!();
    println!("  hart id  : {}", csrr!("mhartid"));
    println!("  instret  : {}", csrr!("minstret"));
    let sp: u64;
    unsafe { asm!("mv {0}, sp", out(reg) sp) };
    println!("  sp       : {sp:#x}");
}

fn fib(n: u64) {
    let (mut a, mut b) = (0u64, 1u64);
    for i in 0..=n {
        println!("  fib({i:>2}) = {a}");
        let next = a.wrapping_add(b);
        a = b;
        b = next;
    }
}

fn primes(limit: u64) {
    let mut count = 0;
    for n in 2..limit {
        let mut d = 2;
        let mut prime = true;
        while d * d <= n {
            if n % d == 0 {
                prime = false;
                break;
            }
            d += 1;
        }
        if prime {
            count += 1;
            if limit <= 1000 {
                print!("{n} ");
            }
        }
    }
    if limit <= 1000 {
        println!();
    }
    println!("{count} primes below {limit}");
}

/// Escape-time iterations for c = (cx, cy) in 13-bit fixed point.
fn mandel_iter(cx: i64, cy: i64, max: usize) -> usize {
    const SHIFT: i64 = 13;
    let (mut x, mut y) = (0i64, 0i64);
    for i in 0..max {
        let x2 = (x * x) >> SHIFT;
        let y2 = (y * y) >> SHIFT;
        if x2 + y2 > 4 << SHIFT {
            return i;
        }
        y = ((2 * x * y) >> SHIFT) + cy;
        x = x2 - y2 + cx;
    }
    max
}

/// True-colour Mandelbrot. Each character cell is two pixels stacked with
/// "▀" (foreground = top pixel, background = bottom pixel).
fn mandel(cols: u64) {
    const ONE: i64 = 1 << 13;
    const MAX: usize = 64;
    // Deep navy -> violet -> orange -> pale yellow.
    const RAMP: [(u8, u8, u8); 12] = [
        (12, 14, 40),
        (25, 24, 82),
        (54, 31, 120),
        (92, 38, 140),
        (134, 48, 138),
        (176, 65, 118),
        (212, 92, 90),
        (236, 128, 64),
        (247, 168, 56),
        (250, 205, 92),
        (252, 232, 150),
        (255, 248, 214),
    ];
    // sqrt mapping spreads the ramp over the narrow band near the set's edge.
    let isqrt = |n: usize| (0..).take_while(|k: &usize| k * k <= n).last().unwrap_or(0);
    let color = |i: usize| if i >= MAX { (0, 0, 0) } else { RAMP[isqrt(i * 2).min(RAMP.len() - 1)] };

    let cols = cols.clamp(16, 200) as i64;
    let rows = cols * 3 / 8; // character rows; pixels are 2x taller, cells ~2:1
    let pixel_rows = rows * 2;
    for row in 0..rows {
        print!("  ");
        for col in 0..cols {
            let cx = -2 * ONE - ONE / 4 + col * (3 * ONE) / cols;
            let top = mandel_iter(cx, -ONE * 9 / 8 + (2 * row) * (ONE * 9 / 4) / pixel_rows, MAX);
            let bot = mandel_iter(cx, -ONE * 9 / 8 + (2 * row + 1) * (ONE * 9 / 4) / pixel_rows, MAX);
            let (t, b) = (color(top), color(bot));
            print!("\x1b[38;2;{};{};{};48;2;{};{};{}m▀", t.0, t.1, t.2, b.0, b.1, b.2);
        }
        println!("\x1b[0m");
    }
}

fn atomics() {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..1000 {
        COUNTER.fetch_add(1, Ordering::SeqCst); // amoadd.d
    }
    let swapped = COUNTER.compare_exchange(1000, 42, Ordering::SeqCst, Ordering::SeqCst); // lr/sc
    let old = COUNTER.swap(7, Ordering::SeqCst); // amoswap.d
    println!("  fetch_add x1000 -> 1000, compare_exchange -> {swapped:?}, swap old = {old}");
    println!("  final = {}", COUNTER.load(Ordering::SeqCst));
}
