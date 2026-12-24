//! Native runner: the fastest way to develop and debug the emulator.
//!
//! See USAGE for the options.

use riscv_emu_core::cpu::ABI_NAMES;
use riscv_emu_core::devices::clint::TIMEBASE_HZ;
use riscv_emu_core::devices::framebuffer;
use riscv_emu_core::{fdt, BootConfig, ExitReason, Machine, Status};
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const USAGE: &str = "\
usage: riscv-emu <image> [options]

  <image>            ELF or raw binary; with --bios, also a Linux Image

  --bios FILE        boot through M-mode firmware (OpenSBI fw_dynamic.bin);
                     <image> then runs in S-mode with a device tree
  --initrd FILE      initial RAM disk (with --bios)
  --append TEXT      kernel command line (with --bios)
  --disk FILE        virtio disk image; guest writes stay in memory
  --mem MB           RAM size (default 128)

  --input TEXT       scripted keyboard input; \\n is Enter
  --prompt TEXT      send --input one line at a time, each time the guest's
                     output ends with TEXT
  --quiet-secs N     with --input: stop after N guest seconds of silence (default 2)
  --max-steps N      stop after N instructions
  --trace            print every instruction
  --screenshot FILE  write the framebuffer as a PPM image on exit
  --dump-dtb FILE    write the generated device tree and exit";

struct Args {
    image: String,
    trace: bool,
    max_steps: u64,
    mem_mb: usize,
    input: Option<String>,
    disk: Option<String>,
    quiet_secs: u64,
    bios: Option<String>,
    initrd: Option<String>,
    append: String,
    prompt: Option<String>,
    screenshot: Option<String>,
    dump_dtb: Option<String>,
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut args = Args {
        image: String::new(),
        trace: false,
        max_steps: u64::MAX,
        mem_mb: 128,
        input: None,
        disk: None,
        quiet_secs: 2,
        bios: None,
        initrd: None,
        append: String::new(),
        prompt: None,
        screenshot: None,
        dump_dtb: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--trace" => args.trace = true,
            "--max-steps" => args.max_steps = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--mem" => args.mem_mb = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--bios" => args.bios = Some(it.next().unwrap_or_else(|| usage())),
            "--initrd" => args.initrd = Some(it.next().unwrap_or_else(|| usage())),
            "--append" => args.append = it.next().unwrap_or_else(|| usage()),
            "--prompt" => args.prompt = Some(it.next().unwrap_or_else(|| usage())),
            "--screenshot" => args.screenshot = Some(it.next().unwrap_or_else(|| usage())),
            "--dump-dtb" => args.dump_dtb = Some(it.next().unwrap_or_else(|| usage())),
            "--quiet-secs" => args.quiet_secs = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--disk" => args.disk = Some(it.next().unwrap_or_else(|| usage())),
            "--input" => args.input = Some(it.next().unwrap_or_else(|| usage()).replace("\\n", "\n")),
            "-h" | "--help" => usage(),
            _ if args.image.is_empty() => args.image = a,
            _ => usage(),
        }
    }
    if args.image.is_empty() && args.dump_dtb.is_none() {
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

fn read_file(path: &String) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("cannot read {path}: {e}");
        std::process::exit(2);
    })
}

fn main() {
    let args = parse_args();
    if let Some(path) = &args.dump_dtb {
        let dtb =
            fdt::build(&fdt::Config { dram_size: (args.mem_mb as u64) << 20, cmdline: &args.append, initrd: None });
        std::fs::write(path, dtb).unwrap_or_else(|e| eprintln!("cannot write {path}: {e}"));
        return;
    }
    let image = read_file(&args.image);
    let mut m = Machine::new(args.mem_mb << 20);
    if let Some(path) = &args.disk {
        m.attach_disk(read_file(path));
    }
    let loaded = match &args.bios {
        Some(bios) => m.boot(&BootConfig {
            firmware: &read_file(bios),
            kernel: &image,
            initrd: args.initrd.as_ref().map(read_file).as_deref(),
            cmdline: &args.append,
        }),
        None => m.load_image(&image),
    };
    if let Err(e) = loaded {
        eprintln!("load error: {e}");
        std::process::exit(2);
    }

    // Keyboard input: scripted, or streamed from stdin on a background thread.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    match &args.input {
        Some(text) if args.prompt.is_none() => m.push_input(text.as_bytes()),
        Some(_) => {} // sent line by line below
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
    let mut lines = args.input.iter().flat_map(|t| t.split_inclusive('\n'));
    let mut tail = Vec::new();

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
        if let (Some(prompt), false) = (&args.prompt, out.is_empty()) {
            tail.extend_from_slice(&out);
            tail.drain(..tail.len().saturating_sub(prompt.len()));
            if tail == prompt.as_bytes() {
                m.push_input(lines.next().unwrap_or("").as_bytes());
            }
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

    if let Some(path) = &args.screenshot {
        let mut ppm = format!("P6 {} {} 255\n", framebuffer::WIDTH, framebuffer::HEIGHT).into_bytes();
        ppm.extend(m.cpu.bus.fb.pixels.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(path, ppm).unwrap_or_else(|e| eprintln!("cannot write {path}: {e}"));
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
