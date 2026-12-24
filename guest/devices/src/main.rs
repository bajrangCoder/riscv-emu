//! Device demo: an S-mode program started by OpenSBI.
//!
//! Exercises the pieces Linux relies on: the SBI, the device tree, hardware
//! floating point, virtio-net, virtio-input and the framebuffer. Draws a
//! Mandelbrot set you can paint on with the mouse. Also runs on QEMU, minus
//! the framebuffer.

#![no_std]
#![no_main]

mod virtio;

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use virtio::{Device, Queue};

// a0 = hart id, a1 = device tree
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
2:  li   t0, 1 << 13          # sstatus.FS = initial: turn the FPU on
    csrs sstatus, t0
    call main
"#
);

// ---- console and SBI --------------------------------------------------------------------

const UART: *mut u8 = 0x1000_0000 as *mut u8;

struct Console;
impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            unsafe {
                while read_volatile(UART.add(5)) & 0x20 == 0 {}
                if b == b'\n' {
                    write_volatile(UART, b'\r');
                }
                write_volatile(UART, b);
            }
        }
        Ok(())
    }
}
macro_rules! println {
    ($($arg:tt)*) => {{ let _ = writeln!(Console, $($arg)*); }};
}

fn sbi(ext: usize, func: usize, a0: usize, a1: usize) -> (isize, usize) {
    let (err, val);
    unsafe { asm!("ecall", inlateout("a0") a0 => err, inlateout("a1") a1 => val, in("a6") func, in("a7") ext) };
    (err, val)
}

fn poweroff() -> ! {
    const SRST: usize = 0x5352_5354;
    sbi(SRST, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn time() -> u64 {
    let t;
    unsafe { asm!("rdtime {}", out(reg) t) };
    t
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("panic: {info}");
    poweroff()
}

// ---- framebuffer ----------------------------------------------------------------------------

const W: usize = 640;
const H: usize = 480;
const FB: *mut u32 = 0x4000_0000 as *mut u32;

/// Whether the device tree at `dtb` describes a framebuffer.
fn has_framebuffer(dtb: *const u8) -> bool {
    let size = unsafe { u32::from_be_bytes(*(dtb.add(4) as *const [u8; 4])) } as usize;
    let blob = unsafe { core::slice::from_raw_parts(dtb, size) };
    blob.windows(18).any(|w| w == b"simple-framebuffer")
}

fn pixel(x: usize, y: usize, rgb: u32) {
    if x < W && y < H {
        unsafe { write_volatile(FB.add(y * W + x), rgb) }
    }
}

fn disc(cx: usize, cy: usize, r: isize, rgb: u32) {
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r * r {
                pixel(cx.wrapping_add_signed(dx), cy.wrapping_add_signed(dy), rgb);
            }
        }
    }
}

/// A thick line, so a fast stroke doesn't break into dots.
fn stroke(from: (usize, usize), to: (usize, usize), rgb: u32) {
    let steps = from.0.abs_diff(to.0).max(from.1.abs_diff(to.1)).max(1);
    let at = |a: usize, b: usize, i: usize| (a * (steps - i) + b * i) / steps;
    for i in 0..=steps {
        disc(at(from.0, to.0, i), at(from.1, to.1, i), 4, rgb);
    }
}

/// In double precision, so this is also a floating-point workout.
fn mandelbrot(cx: f64, cy: f64, scale: f64) {
    for py in 0..H {
        for px in 0..W {
            let (x0, y0) = (cx + (px as f64 - 320.0) * scale, cy + (py as f64 - 240.0) * scale);
            let (mut x, mut y, mut n) = (0.0f64, 0.0f64, 0u32);
            while n < 96 && x * x + y * y < 4.0 {
                (x, y) = (x * x - y * y + x0, 2.0 * x * y + y0);
                n += 1;
            }
            let rgb = if n == 96 {
                0x0a0d12
            } else {
                (n * 5).min(255) << 16 | (n * 3 + 12).min(255) << 8 | (70 + n * 2).min(255)
            };
            pixel(px, py, rgb);
        }
    }
}

// ---- network ----------------------------------------------------------------------------------

const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
const NET_HEADER: [u8; 12] = [0; 12];

fn checksum(data: &[u8]) -> [u8; 2] {
    let mut sum: u32 = data.chunks(2).map(|c| (c[0] as u32) << 8 | *c.get(1).unwrap_or(&0) as u32).sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    (!(sum as u16)).to_be_bytes()
}

/// Resolve the gateway with ARP, then ping it.
fn ping(net: &Device, rx: &mut Queue, tx: &mut Queue) -> Option<u64> {
    let mac: [u8; 6] = core::array::from_fn(|i| net.config_byte(i));
    let wait = |rx: &mut Queue, accept: &mut dyn FnMut(&[u8]) -> bool| {
        let deadline = time() + 20_000_000; // two seconds
        let mut done = false;
        while !done && time() < deadline {
            net.receive(0, rx, |p| done |= p.len() > 12 && accept(&p[12..]));
        }
        done
    };

    let head = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
    net.send(
        1,
        tx,
        &[&NET_HEADER, &head, &mac, &[8, 6, 0, 1, 8, 0, 6, 4, 0, 1], &mac, &GUEST_IP, &[0; 6], &GATEWAY_IP],
    );
    let mut gateway = [0u8; 6];
    let is_reply = &mut |f: &[u8]| {
        let hit = f.len() >= 42 && f[12..14] == [8, 6] && f[20..22] == [0, 2];
        if hit {
            gateway.copy_from_slice(&f[22..28]);
        }
        hit
    };
    if !wait(rx, is_reply) {
        return None;
    }
    println!(
        "  gateway   10.0.2.2 is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        gateway[0], gateway[1], gateway[2], gateway[3], gateway[4], gateway[5]
    );

    let mut icmp = *b"\x08\0\0\0\x12\x34\0\x01riscv-emu ping!!";
    let sum = checksum(&icmp);
    icmp[2..4].copy_from_slice(&sum);
    let mut ip = [0u8; 20];
    ip[0] = 0x45;
    ip[3] = 20 + icmp.len() as u8;
    ip[8] = 64;
    ip[9] = 1;
    ip[12..16].copy_from_slice(&GUEST_IP);
    ip[16..20].copy_from_slice(&GATEWAY_IP);
    let sum = checksum(&ip);
    ip[10..12].copy_from_slice(&sum);
    let sent = time();
    net.send(1, tx, &[&NET_HEADER, &gateway, &mac, &[8, 0], &ip, &icmp]);
    let is_echo =
        &mut |f: &[u8]| f.len() >= 42 && f[12..14] == [8, 0] && f[23] == 1 && f[34] == 0 && f[38..42] == icmp[4..8];
    wait(rx, is_echo).then(|| (time() - sent) / 10)
}

// ---- main ---------------------------------------------------------------------------------------

static mut QUEUES: [Queue; 4] = [const { Queue::new() }; 4];

#[no_mangle]
extern "C" fn main(_hart: usize, dtb: *const u8) -> ! {
    const BASE_EXT: usize = 0x10;
    let (_, spec) = sbi(BASE_EXT, 0, 0, 0);
    let (_, implementation) = sbi(BASE_EXT, 1, 0, 0);
    println!("\n\x1b[1mriscv-emu device demo\x1b[0m, running in S-mode");
    println!(
        "  firmware  SBI {}.{}, {}",
        spec >> 24,
        spec & 0xff_ffff,
        if implementation == 1 { "OpenSBI" } else { "unknown" }
    );

    let [rx, tx, keys, pointer] = unsafe { &mut *addr_of_mut!(QUEUES) };
    match Device::find(1, 0) {
        Some(net) => {
            net.init(&mut [&mut *rx, &mut *tx]);
            net.fill(0, rx);
            match ping(&net, rx, tx) {
                Some(us) => println!("  ping      reply from 10.0.2.2 in {us} us"),
                None => println!("  ping      no reply"),
            }
        }
        None => println!("  network   none"),
    }

    let keyboard = Device::find(18, 0);
    let tablet = Device::find(18, 1);
    if let Some(k) = &keyboard {
        k.init(&mut [&mut *keys]);
        k.fill(0, keys);
    }
    if let Some(t) = &tablet {
        t.init(&mut [&mut *pointer]);
        t.fill(0, pointer);
    }
    println!("  input     keyboard: {}, pointer: {}", keyboard.is_some(), tablet.is_some());

    let screen = has_framebuffer(dtb);
    if screen {
        let start = time();
        mandelbrot(-0.6, 0.0, 0.0052);
        println!("  screen    640x480, Mandelbrot in {} ms (f64)", (time() - start) / 10_000);
        println!("\nPaint on the screen with the mouse; keys 1-5 pick a colour, z zooms in, c redraws.");
    } else {
        println!("  screen    none");
    }
    println!("Press q here to power off.");

    const COLOURS: [u32; 5] = [0x7ee787, 0x79c0ff, 0xe3b341, 0xff7b72, 0xffffff];
    let (mut x, mut y, mut down, mut colour) = (0usize, 0usize, false, COLOURS[0]);
    let mut scale = 0.0052f64;
    let mut pen = None; // where the current stroke has got to
    loop {
        if unsafe { read_volatile(UART.add(5)) } & 1 != 0 && unsafe { read_volatile(UART) } == b'q' {
            println!("bye!");
            poweroff();
        }
        // evdev events: { type: u16, code: u16, value: u32 }
        let mut key = 0;
        let event = |e: &[u8]| (e[0], u16::from_le_bytes([e[2], e[3]]), u32::from_le_bytes([e[4], e[5], e[6], e[7]]));
        if let Some(k) = &keyboard {
            k.receive(0, keys, |e| {
                let (kind, code, value) = event(e);
                if kind == 1 && value == 1 {
                    println!("key {code}");
                    key = code;
                }
            });
        }
        if let Some(t) = &tablet {
            t.receive(0, pointer, |e| match event(e) {
                (3, 0, v) => x = (v as usize * W) >> 15,
                (3, 1, v) => y = (v as usize * H) >> 15,
                (1, 0x110, v) => down = v != 0,
                // SYN: position and button now belong together
                (0, ..) if screen && down => {
                    stroke(pen.unwrap_or((x, y)), (x, y), colour);
                    pen = Some((x, y));
                }
                (0, ..) => pen = None,
                _ => {}
            });
        }
        if screen {
            match key {
                2..=6 => colour = COLOURS[key as usize - 2],
                44 => {
                    scale *= 0.5; // z
                    mandelbrot(-0.745, 0.11, scale);
                }
                46 => {
                    scale = 0.0052; // c
                    mandelbrot(-0.6, 0.0, scale);
                }
                _ => {}
            }
        }
    }
}
