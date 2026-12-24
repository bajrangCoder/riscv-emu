//! User-space programs. These run in U-mode and can only reach the kernel
//! through `ecall`; touching a machine CSR gets them killed.

use crate::sched::{self, State, TaskInfo, MAX_TASKS};
use core::arch::asm;
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

// ---- system call wrappers ------------------------------------------------------------

#[inline(always)]
fn syscall(num: u64, a0: u64, a1: u64) -> u64 {
    let ret;
    unsafe { asm!("ecall", inlateout("a0") a0 => ret, in("a1") a1, in("a7") num) };
    ret
}

fn write(bytes: &[u8]) {
    syscall(sched::SYS_WRITE, bytes.as_ptr() as u64, bytes.len() as u64);
}
fn read(buf: &mut [u8]) -> usize {
    syscall(sched::SYS_READ, buf.as_mut_ptr() as u64, buf.len() as u64) as usize
}
fn sleep_ms(ms: u64) {
    syscall(sched::SYS_SLEEP_MS, ms, 0);
}
fn getpid() -> usize {
    syscall(sched::SYS_GETPID, 0, 0) as usize
}
fn kill(pid: usize) -> bool {
    syscall(sched::SYS_KILL, pid as u64, 0) != sched::ERR
}
fn spawn(program: usize) -> Option<usize> {
    let r = syscall(sched::SYS_SPAWN, program as u64, 0);
    (r != sched::ERR).then_some(r as usize)
}
fn task_info(pid: usize) -> Option<TaskInfo> {
    let mut info = core::mem::MaybeUninit::<TaskInfo>::uninit();
    let ok = syscall(sched::SYS_TASK_INFO, pid as u64, info.as_mut_ptr() as u64);
    (ok == 1).then(|| unsafe { info.assume_init() })
}
fn poweroff() -> ! {
    syscall(sched::SYS_POWEROFF, 0, 0);
    unreachable!()
}

/// `rdtime` is allowed from U-mode because the kernel set mcounteren.TM.
fn uptime_ms() -> u64 {
    let t: u64;
    unsafe { asm!("csrr {}, time", out(reg) t) };
    crate::dev::ticks_to_ms(t)
}

pub struct Out;

impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write(s.as_bytes());
        Ok(())
    }
}

// ---- per-task work counters (shared memory, shown by ps) -----------------------------

/// Lives in `.udata`, the one writable region every task's page table maps.
#[link_section = ".udata"]
static WORK: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];

pub fn reset_counter(pid: usize) {
    WORK[pid].store(0, Ordering::Relaxed);
}

// ---- programs ---------------------------------------------------------------------

/// Programs the shell can `spawn`, by index.
pub const PROGRAMS: &[(&str, extern "C" fn() -> !)] = &[
    ("counter", counter_main),
    ("clock", clock_main),
    ("primes", primes_main),
    ("crasher", crasher_main),
    ("snoop", snoop_main),
];

/// Runs in M-mode: sleep until the next interrupt.
pub extern "C" fn idle_main() -> ! {
    loop {
        unsafe { asm!("wfi") };
    }
}

/// A CPU hog that never yields. Only the timer can take the CPU away from it.
pub extern "C" fn counter_main() -> ! {
    let pid = getpid();
    loop {
        WORK[pid].fetch_add(1, Ordering::Relaxed);
    }
}

/// Mostly asleep: wakes once a second.
pub extern "C" fn clock_main() -> ! {
    let pid = getpid();
    loop {
        sleep_ms(1000);
        WORK[pid].fetch_add(1, Ordering::Relaxed);
    }
}

/// Real work: counts primes forever by trial division.
pub extern "C" fn primes_main() -> ! {
    let pid = getpid();
    let mut n: u64 = 2;
    loop {
        if (2..).take_while(|d| d * d <= n).all(|d| !n.is_multiple_of(d)) {
            WORK[pid].fetch_add(1, Ordering::Relaxed);
        }
        n += 1;
    }
}

/// Tries to read a machine-mode CSR from U-mode. The kernel kills it.
pub extern "C" fn crasher_main() -> ! {
    let v: u64;
    unsafe { asm!("csrr {}, mstatus", out(reg) v) };
    uprintln!("crasher: read mstatus = {v:#x}?! (this should never print)");
    loop {
        core::hint::spin_loop();
    }
}

/// Tries to read the shell's stack. It isn't mapped in this task's page
/// table, so the load page-faults and the kernel kills us.
pub extern "C" fn snoop_main() -> ! {
    let target = sched::stack_range(sched::SHELL).1 - 64;
    uprintln!("snoop: peeking at the shell's stack at {target:#x}...");
    let v = unsafe { core::ptr::read_volatile(target as *const u64) };
    uprintln!("snoop: read {v:#x}. Isolation is broken!");
    loop {
        core::hint::spin_loop();
    }
}

// ---- shell ------------------------------------------------------------------------

pub extern "C" fn shell_main() -> ! {
    uprintln!("\x1b[1mrv64 mini kernel\x1b[0m: preemptive multitasking on your emulated CPU.");
    uprintln!("Two \x1b[33mcounter\x1b[0m tasks are spinning flat out right now, yet this shell");
    uprintln!("stays responsive: the timer preempts them every 10 ms. Try \x1b[1mtop\x1b[0m.\n");
    uprintln!("Type \x1b[1mhelp\x1b[0m for commands.\n");

    let mut line = [0u8; 96];
    loop {
        uprint!("\x1b[32m$\x1b[0m ");
        let len = read_line(&mut line);
        let cmd = core::str::from_utf8(&line[..len]).unwrap_or("").trim();
        run(cmd);
    }
}

fn read_line(buf: &mut [u8]) -> usize {
    let mut len = 0;
    let mut ch = [0u8; 1];
    loop {
        if read(&mut ch) == 0 {
            continue;
        }
        match ch[0] {
            b'\r' | b'\n' => {
                uprintln!();
                return len;
            }
            0x7f | 0x08 => {
                if len > 0 {
                    len -= 1;
                    uprint!("\x08 \x08");
                }
            }
            c @ 0x20..=0x7e if len < buf.len() => {
                buf[len] = c;
                len += 1;
                write(&[c]);
            }
            _ => {}
        }
    }
}

fn run(line: &str) {
    let mut words = line.split_whitespace();
    let Some(cmd) = words.next() else { return };
    let arg = words.next();
    let num = |default: u64| arg.and_then(|a| a.parse::<u64>().ok()).unwrap_or(default);

    match cmd {
        "help" => {
            uprintln!("  ps                 list tasks: state, mode, CPU time, work done");
            uprintln!("  top [n]            live ps, refreshed every 500 ms (n frames, default 10)");
            uprintln!("  spawn <program>    start counter | clock | primes | crasher | snoop");
            uprintln!("  kill <pid>         stop a task");
            uprintln!("  sleep <ms>         block this shell; other tasks keep running");
            uprintln!("  uptime             time since boot (rdtime from U-mode)");
            uprintln!("  echo <text>        print text");
            uprintln!("  clear              clear the screen");
            uprintln!("  poweroff           shut the machine down");
        }
        "ps" => ps(),
        "top" => {
            for i in 0..num(10).clamp(1, 120) {
                if i > 0 {
                    sleep_ms(500);
                }
                uprint!("\x1b[H\x1b[2J");
                // No floats: the kernel leaves the FPU off and doesn't save its registers.
                let up = uptime_ms();
                uprintln!(
                    "\x1b[1mtop\x1b[0m  up {}.{}s  (frame {}/{})\n",
                    up / 1000,
                    up % 1000 / 100,
                    i + 1,
                    num(10).clamp(1, 120)
                );
                ps();
            }
        }
        "spawn" => {
            let name = arg.unwrap_or("");
            match PROGRAMS.iter().position(|(n, _)| *n == name) {
                Some(prog) => match spawn(prog) {
                    Some(pid) => uprintln!("started {name} as pid {pid}"),
                    None => uprintln!("no free task slots (max {MAX_TASKS})"),
                },
                None => uprintln!("usage: spawn counter|clock|primes|crasher|snoop"),
            }
        }
        "kill" => match arg.and_then(|a| a.parse::<usize>().ok()) {
            Some(pid) if kill(pid) => uprintln!("killed pid {pid}"),
            Some(pid) => uprintln!("can't kill pid {pid}"),
            None => uprintln!("usage: kill <pid>"),
        },
        "sleep" => {
            let ms = num(1000);
            let start = uptime_ms();
            sleep_ms(ms);
            uprintln!("slept {} ms", uptime_ms() - start);
        }
        "uptime" => {
            let ms = uptime_ms();
            uprintln!("up {}.{:03}s", ms / 1000, ms % 1000);
        }
        "echo" => uprintln!("{}", line.trim_start_matches("echo").trim_start()),
        "clear" => uprint!("\x1b[H\x1b[2J"),
        "poweroff" | "exit" => poweroff(),
        other => uprintln!("unknown command: {other} (try help)"),
    }
}

fn ps() {
    uprintln!("\x1b[2m  PID  NAME      STATE     MODE  CPU ms       WORK\x1b[0m");
    // Snapshot first: our own syscalls keep adding CPU time while we print.
    let tasks: [Option<TaskInfo>; MAX_TASKS] = core::array::from_fn(task_info);
    let total: u64 = tasks.iter().flatten().map(|t| t.cpu_ticks).sum::<u64>().max(1);
    for (pid, t) in tasks.iter().enumerate() {
        let Some(t) = t else { continue };
        let color = match t.state {
            State::Running => "\x1b[32m",
            State::Ready => "\x1b[33m",
            State::Exited => "\x1b[2m",
            _ => "",
        };
        let pct = t.cpu_ticks * 100 / total;
        uprintln!(
            "  {pid:>3}  {:<8}  {color}{:<8}\x1b[0m  {:<4}  {:>6} {:>3}%  {:>9}",
            t.name,
            t.state.name(),
            if t.machine_mode { "M" } else { "U" },
            crate::dev::ticks_to_ms(t.cpu_ticks),
            pct,
            WORK[pid].load(Ordering::Relaxed)
        );
    }
}
