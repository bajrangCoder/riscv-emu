//! Native runner: the fastest way to develop and debug the emulator.
//!
//!   riscv-emu <image.elf|image.bin> [--disk FILE] [--trace] [--max-steps N] [--mem MB] [--input TEXT]

use riscv_emu_core::cpu::ABI_NAMES;
use riscv_emu_core::devices::clint::TIMEBASE_HZ;
use riscv_emu_core::{ExitReason, Machine, Status};
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Args {
    image: String,
    trace: bool,
    max_steps: u64,
    mem_mb: usize,
    input: Option<String>,
    disk: Option<String>,
    quiet_secs: u64,
}

fn usage() -> ! {
    eprintln!("usage: riscv-emu <image> [--disk FILE] [--trace] [--max-steps N] [--mem MB] [--input TEXT] [--quiet-secs N]");
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut args = Args { image: String::new(), trace: false, max_steps: u64::MAX, mem_mb: 128, input: None, disk: None, quiet_secs: 2 };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--trace" => args.trace = true,
            "--max-steps" => args.max_steps = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--mem" => args.mem_mb = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            // Scripted keyboard input; "\n" escapes are expanded.
            // virtio block device image; guest writes stay in memory.
            // Scripted runs: stop after this many guest seconds without output.
            "--quiet-secs" => args.quiet_secs = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--disk" => args.disk = Some(it.next().unwrap_or_else(|| usage())),
            "--input" => args.input = Some(it.next().unwrap_or_else(|| usage()).replace("\\n", "\n")),
            "-h" | "--help" => usage(),
            _ if args.image.is_empty() => args.image = a,
            _ => usage(),
        }
    }
    if args.image.is_empty() {
        usage();
    }
    args
}

fn dump_regs(m: &Machine) {
    eprintln!("pc  = {:#018x}", m.cpu.pc);
    for row in 0..8 {
        let line: Vec<String> = (0..4)
            .map(|col| {
                let r = row * 4 + col;
                format!("{:>4} = {:#018x}", ABI_NAMES[r], m.cpu.regs[r])
            })
            .collect();
        eprintln!("{}", line.join("  "));
    }
}

fn main() {
    let args = parse_args();
    let image = std::fs::read(&args.image).unwrap_or_else(|e| {
        eprintln!("cannot read {}: {e}", args.image);
        std::process::exit(2);
    });

    let mut m = Machine::new(args.mem_mb << 20);
    if let Some(path) = &args.disk {
        match std::fs::read(path) {
            Ok(img) => m.attach_disk(img),
            Err(e) => {
                eprintln!("cannot read disk {path}: {e}");
                std::process::exit(2);
            }
        }
    }
    if let Err(e) = m.load_image(&image) {
        eprintln!("load error: {e}");
        std::process::exit(2);
    }

    // Keyboard input: scripted, or streamed from stdin on a background thread.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    match &args.input {
        Some(text) => m.push_input(text.as_bytes()),
        None => {
            std::thread::spawn(move || {
                let mut buf = [0u8; 256];
                let mut stdin = std::io::stdin();
                while let Ok(n) = stdin.read(&mut buf) {
                    if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
        }
    }

    let mut stdout = std::io::stdout();
    let start = Instant::now();
    let mut executed: u64 = 0;
    let scripted = args.input.is_some();
    // Scripted runs stop once input is used up and the guest has been quiet
    // for this much guest time (it may have background tasks that never end).
    let quiet_ticks: u64 = args.quiet_secs * TIMEBASE_HZ;
    let mut last_activity = 0u64;

    while m.status == Status::Running && executed < args.max_steps {
        if args.trace {
            let pc = m.cpu.pc;
            eprintln!("{pc:#010x}: {}", m.cpu.peek_inst());
            m.step();
            executed += 1;
        } else {
            executed += m.run((args.max_steps - executed).min(1_000_000));
        }

        let now = m.cpu.bus.clint.mtime;
        let out = m.take_output();
        if !out.is_empty() {
            stdout.write_all(&out).ok();
            stdout.flush().ok();
        }
        if !out.is_empty() || m.has_pending_input() {
            last_activity = now;
        }

        if scripted {
            if m.idle {
                m.idle = false;
                // Nobody is waiting on real time here: skip straight to the next timer.
                match m.ticks_until_timer() {
                    Some(t) if m.cpu.wfi => m.advance_time(t.max(1)),
                    _ if !m.has_pending_input() => last_activity = 0, // stuck waiting for input
                    _ => {}
                }
            }
            if !m.has_pending_input() && now.saturating_sub(last_activity) > quiet_ticks {
                eprintln!("\n[riscv-emu] scripted input used up and the guest went quiet; stopping");
                break;
            }
        } else if m.idle {
            // Sleep until input arrives or 10 ms pass, then let that real time pass for the guest.
            m.idle = false;
            let slept = Instant::now();
            if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(10)) {
                m.push_input(&bytes);
            }
            m.advance_time(slept.elapsed().as_nanos() as u64 * TIMEBASE_HZ / 1_000_000_000);
        } else {
            while let Ok(bytes) = rx.try_recv() {
                m.push_input(&bytes);
            }
        }
    }

    let secs = start.elapsed().as_secs_f64();
    eprintln!(
        "\n[riscv-emu] {executed} instructions in {secs:.3}s ({:.1} MIPS)",
        executed as f64 / secs.max(1e-9) / 1e6
    );
    let tlb = &m.cpu.tlb;
    if tlb.misses > 0 {
        eprintln!(
            "[riscv-emu] Sv39: {} TLB hits, {} page-table walks ({:.2}% hit rate)",
            tlb.hits,
            tlb.misses,
            100.0 * tlb.hits as f64 / (tlb.hits + tlb.misses) as f64
        );
    }

    let code = match &m.status {
        Status::Running => {
            eprintln!("[riscv-emu] stopped while running");
            0
        }
        Status::Exited(ExitReason::Pass) => {
            eprintln!("[riscv-emu] guest powered off (PASS)");
            0
        }
        Status::Exited(ExitReason::Fail(c)) => {
            eprintln!("[riscv-emu] guest exited with FAIL code {c}");
            *c as i32
        }
        Status::Exited(ExitReason::Reset) => {
            eprintln!("[riscv-emu] guest requested reset");
            0
        }
        Status::Exited(ExitReason::Fault(msg)) => {
            eprintln!("[riscv-emu] FAULT: {msg}");
            dump_regs(&m);
            1
        }
    };
    std::process::exit(code);
}
