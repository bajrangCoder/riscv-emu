//! Tasks, the scheduler, the trap handler and system calls.

use crate::dev;
use crate::user;
use crate::vm;
use core::arch::asm;
use core::ptr::addr_of_mut;

pub const MAX_TASKS: usize = 8;
pub const IDLE: usize = 0;
pub const SHELL: usize = 1;
const STACK_SIZE: usize = 16 * 1024;
const QUANTUM: u64 = dev::TIMEBASE_HZ / 100; // 10 ms

// Syscall numbers (a7). Linux numbers where one exists.
pub const SYS_READ: u64 = 63;
pub const SYS_WRITE: u64 = 64;
pub const SYS_EXIT: u64 = 93;
pub const SYS_SLEEP_MS: u64 = 101;
pub const SYS_YIELD: u64 = 124;
pub const SYS_KILL: u64 = 129;
pub const SYS_GETPID: u64 = 172;
pub const SYS_SPAWN: u64 = 500;
pub const SYS_TASK_INFO: u64 = 501;
pub const SYS_POWEROFF: u64 = 502;
pub const ERR: u64 = u64::MAX;

/// Saved registers of a task. Layout is shared with entry.S.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Frame {
    pub regs: [u64; 32],
    pub pc: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Free,
    Ready,
    Running,
    Sleeping,
    Reading,
    Exited,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Free => "free",
            State::Ready => "ready",
            State::Running => "running",
            State::Sleeping => "sleeping",
            State::Reading => "reading",
            State::Exited => "exited",
        }
    }
}

#[derive(Clone, Copy)]
struct Task {
    name: &'static str,
    frame: Frame,
    state: State,
    machine_mode: bool,
    wake_at: u64,
    /// Timer ticks spent running.
    cpu_ticks: u64,
    /// This task's address space (Sv39 root page table).
    satp: u64,
}

const EMPTY: Task = Task {
    name: "",
    frame: Frame { regs: [0; 32], pc: 0 },
    state: State::Free,
    machine_mode: false,
    wake_at: 0,
    cpu_ticks: 0,
    satp: 0,
};

/// What `ps` shows. Filled in by SYS_TASK_INFO.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TaskInfo {
    pub name: &'static str,
    pub state: State,
    pub machine_mode: bool,
    pub cpu_ticks: u64,
}

struct Rx {
    buf: [u8; 256],
    head: usize,
    len: usize,
}

impl Rx {
    fn push(&mut self, b: u8) {
        if self.len < self.buf.len() {
            self.buf[(self.head + self.len) % self.buf.len()] = b;
            self.len += 1;
        }
    }
    fn pop(&mut self) -> Option<u8> {
        (self.len > 0).then(|| {
            let b = self.buf[self.head];
            self.head = (self.head + 1) % self.buf.len();
            self.len -= 1;
            b
        })
    }
}

struct Kernel {
    tasks: [Task; MAX_TASKS],
    current: usize,
    /// The task the CPU was last handed to, and when its time slice ends.
    dispatched: usize,
    slice_end: u64,
    /// When the current task started running (for CPU accounting).
    dispatched_at: u64,
    rx: Rx,
    context_switches: u64,
    active_satp: u64,
}

/// Page-aligned so each task's page table can map exactly its own stack.
#[repr(C, align(4096))]
struct Stack([u8; STACK_SIZE]);

static mut KERNEL: Kernel = Kernel {
    tasks: [EMPTY; MAX_TASKS],
    current: IDLE,
    dispatched: usize::MAX,
    slice_end: 0,
    dispatched_at: 0,
    rx: Rx { buf: [0; 256], head: 0, len: 0 },
    context_switches: 0,
    active_satp: 0,
};
static mut STACKS: [Stack; MAX_TASKS] = [const { Stack([0; STACK_SIZE]) }; MAX_TASKS];

/// Single hart and interrupts are off whenever kernel code runs, so a plain
/// `&mut` to the global is fine.
fn k() -> &'static mut Kernel {
    unsafe { &mut *addr_of_mut!(KERNEL) }
}

extern "C" {
    fn restore_frame(frame: *mut Frame) -> !;
}

// ---- task management ------------------------------------------------------------

/// [start, end) of task `pid`'s stack.
pub fn stack_range(pid: usize) -> (usize, usize) {
    let lo = unsafe { addr_of_mut!(STACKS[pid]) as usize };
    (lo, lo + STACK_SIZE)
}

pub fn spawn(name: &'static str, entry: extern "C" fn() -> !, machine_mode: bool) -> Option<usize> {
    let k = k();
    let pid = k.tasks.iter().position(|t| matches!(t.state, State::Free | State::Exited))?;
    let stack = stack_range(pid);
    let mut frame = Frame { regs: [0; 32], pc: entry as usize as u64 };
    frame.regs[2] = stack.1 as u64; // sp
    frame.regs[10] = pid as u64; // a0
    let satp = if machine_mode { 0 } else { vm::build_address_space(pid, stack) };
    k.tasks[pid] = Task { name, frame, state: State::Ready, machine_mode, wake_at: 0, cpu_ticks: 0, satp };
    user::reset_counter(pid);
    Some(pid)
}

pub fn boot() -> ! {
    spawn("idle", user::idle_main, true);
    spawn("shell", user::shell_main, false);
    spawn("clock", user::clock_main, false);
    spawn("counter", user::counter_main, false);
    spawn("counter", user::counter_main, false);

    unsafe {
        // Machine timer + machine external (PLIC) interrupts.
        asm!("csrw mie, {}", in(reg) (1u64 << 7) | (1 << 11));
    }
    kprintln!("\x1b[1;36m[kernel]\x1b[0m started {} tasks, entering user mode\n", 5);

    let k = k();
    k.current = SHELL;
    k.tasks[SHELL].state = State::Running;
    let frame = dispatch(dev::mtime());
    unsafe { restore_frame(frame) }
}

/// Round robin over runnable tasks; the idle task only when nothing else can run.
fn schedule() {
    let k = k();
    if k.tasks[k.current].state == State::Running {
        k.tasks[k.current].state = State::Ready;
    }
    let next = (1..=MAX_TASKS)
        .map(|i| (k.current + i) % MAX_TASKS)
        .find(|&i| i != IDLE && k.tasks[i].state == State::Ready)
        .unwrap_or(IDLE);
    k.current = next;
    k.tasks[next].state = State::Running;
}

fn switch_to(pid: usize) {
    let k = k();
    if k.tasks[k.current].state == State::Running {
        k.tasks[k.current].state = State::Ready;
    }
    k.current = pid;
    k.tasks[pid].state = State::Running;
}

/// Prepare to return to `k.current`: arm the timer and set the privilege mode.
fn dispatch(now: u64) -> *mut Frame {
    let k = k();
    if k.current != k.dispatched {
        k.dispatched = k.current;
        k.slice_end = now + QUANTUM;
        k.context_switches += 1;
    }
    // Tickless idle: when only the idle task runs, wake up for the next
    // sleeper instead of every 10 ms.
    let mut deadline = if k.current == IDLE { u64::MAX } else { k.slice_end };
    for t in k.tasks.iter().filter(|t| t.state == State::Sleeping) {
        deadline = deadline.min(t.wake_at);
    }
    dev::set_timer(deadline);

    // mret goes to MPP with MIE := MPIE, so tasks always run with interrupts on.
    let mpp: u64 = if k.tasks[k.current].machine_mode { 3 << 11 } else { 0 };
    unsafe {
        asm!("csrc mstatus, {}", in(reg) 3u64 << 11);
        asm!("csrs mstatus, {}", in(reg) mpp | 1 << 7);
    }
    // Switch address spaces. M-mode (idle, kernel) ignores satp.
    let t = &k.tasks[k.current];
    if !t.machine_mode && t.satp != k.active_satp {
        k.active_satp = t.satp;
        unsafe { asm!("csrw satp, {}", "sfence.vma", in(reg) t.satp) };
    }
    k.dispatched_at = now;
    &mut k.tasks[k.current].frame
}

fn wake_sleepers(now: u64) {
    for t in k().tasks.iter_mut() {
        if t.state == State::Sleeping && t.wake_at <= now {
            t.state = State::Ready;
        }
    }
}

// ---- traps ----------------------------------------------------------------------

#[no_mangle]
extern "C" fn trap_handler(_frame: *mut Frame) -> *mut Frame {
    let k = k();
    let now = dev::mtime();
    k.tasks[k.current].cpu_ticks += now.saturating_sub(k.dispatched_at);

    let (mcause, mtval): (u64, u64);
    unsafe {
        asm!("csrr {}, mcause", out(reg) mcause);
        asm!("csrr {}, mtval", out(reg) mtval);
    }
    let interrupt = mcause >> 63 == 1;
    let code = mcause & 0xff;

    match (interrupt, code) {
        (true, 7) => {
            // Machine timer: wake sleepers, preempt when the slice is used up.
            wake_sleepers(now);
            if now >= k.slice_end || k.current == IDLE {
                schedule();
            }
        }
        (true, 11) => external_interrupt(),
        (false, 8) | (false, 11) => {
            // ecall from U-mode or M-mode
            k.tasks[k.current].frame.pc += 4;
            syscall(now);
        }
        (false, cause) => {
            let t = &mut k.tasks[k.current];
            kprintln!(
                "\x1b[31m[kernel] killed pid {} ({}): {} at pc={:#x}, mtval={:#x}\x1b[0m",
                k.current,
                t.name,
                cause_name(cause),
                t.frame.pc,
                mtval
            );
            t.state = State::Exited;
            schedule();
        }
        (true, _) => {}
    }
    dispatch(dev::mtime())
}

fn external_interrupt() {
    let k = k();
    loop {
        let irq = dev::plic_claim();
        if irq == 0 {
            break;
        }
        if irq == dev::UART_IRQ {
            while let Some(b) = dev::getc() {
                k.rx.push(b);
            }
        }
        dev::plic_complete(irq);
    }
    // Hand the CPU straight to a task blocked in read() so typing stays snappy
    // even while CPU hogs are running.
    if k.rx.len > 0 {
        if let Some(pid) = k.tasks.iter().position(|t| t.state == State::Reading) {
            k.tasks[pid].state = State::Ready;
            switch_to(pid);
        }
    }
}

fn cause_name(code: u64) -> &'static str {
    match code {
        0 => "misaligned fetch",
        1 => "fetch access fault",
        2 => "illegal instruction",
        3 => "breakpoint",
        4 => "misaligned load",
        5 => "load access fault",
        6 => "misaligned store",
        7 => "store access fault",
        12 => "instruction page fault",
        13 => "load page fault",
        15 => "store page fault",
        _ => "exception",
    }
}

// ---- system calls -----------------------------------------------------------------

/// The user buffer a syscall writes to: read(a0, a1) or task_info(_, a1).
fn a0_or_a1(num: u64, a0: u64, a1: u64) -> usize {
    if num == SYS_READ { a0 as usize } else { a1 as usize }
}

fn buf_len(num: u64, a1: u64) -> usize {
    if num == SYS_READ { a1 as usize } else { core::mem::size_of::<TaskInfo>() }
}

fn syscall(now: u64) {
    let k = k();
    let caller = k.current;
    let f = k.tasks[caller].frame;
    let (num, a0, a1) = (f.regs[17], f.regs[10], f.regs[11]);

    let ret: Option<u64> = match num {
        SYS_WRITE if !vm::user_can_read(stack_range(caller), a0 as usize, a1 as usize) => Some(ERR),
        SYS_READ | SYS_TASK_INFO if !vm::user_can_write(stack_range(caller), a0_or_a1(num, a0, a1), buf_len(num, a1)) => {
            Some(ERR)
        }
        SYS_WRITE => {
            let bytes = unsafe { core::slice::from_raw_parts(a0 as *const u8, a1 as usize) };
            bytes.iter().copied().for_each(dev::putc);
            Some(a1)
        }
        SYS_READ => {
            if k.rx.len == 0 {
                // Block: re-run this ecall once input arrives.
                k.tasks[caller].frame.pc -= 4;
                k.tasks[caller].state = State::Reading;
                schedule();
                None
            } else {
                let buf = unsafe { core::slice::from_raw_parts_mut(a0 as *mut u8, a1 as usize) };
                let mut n = 0;
                while n < buf.len() {
                    match k.rx.pop() {
                        Some(b) => buf[n] = b,
                        None => break,
                    }
                    n += 1;
                }
                Some(n as u64)
            }
        }
        SYS_SLEEP_MS => {
            k.tasks[caller].wake_at = now + dev::ms_to_ticks(a0);
            k.tasks[caller].state = State::Sleeping;
            schedule();
            Some(0)
        }
        SYS_YIELD => {
            schedule();
            Some(0)
        }
        SYS_EXIT => {
            k.tasks[caller].state = State::Exited;
            schedule();
            None
        }
        SYS_GETPID => Some(caller as u64),
        SYS_KILL => {
            let pid = a0 as usize;
            if pid == IDLE || pid == SHELL || pid >= MAX_TASKS || matches!(k.tasks[pid].state, State::Free | State::Exited) {
                Some(ERR)
            } else {
                k.tasks[pid].state = State::Exited;
                if pid == caller {
                    schedule();
                }
                Some(0)
            }
        }
        SYS_SPAWN => match user::PROGRAMS.get(a0 as usize) {
            Some(&(name, entry)) => Some(spawn(name, entry, false).map_or(ERR, |p| p as u64)),
            None => Some(ERR),
        },
        SYS_TASK_INFO => {
            let pid = a0 as usize;
            match k.tasks.get(pid) {
                Some(t) if t.state != State::Free => {
                    let info = TaskInfo { name: t.name, state: t.state, machine_mode: t.machine_mode, cpu_ticks: t.cpu_ticks };
                    unsafe { (a1 as *mut TaskInfo).write(info) };
                    Some(1)
                }
                _ => Some(0),
            }
        }
        SYS_POWEROFF => {
            kprintln!("\x1b[1;36m[kernel]\x1b[0m {} context switches, powering off", k.context_switches);
            dev::poweroff(0)
        }
        _ => Some(ERR),
    };
    if let Some(r) = ret {
        k.tasks[caller].frame.regs[10] = r;
    }
}
