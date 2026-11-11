//! Per-task Sv39 address spaces.
//!
//! Every task gets its own three-level page table that identity-maps only
//! what user mode may touch (see link.x): kernel text + rodata (R|X), the
//! shared `.udata` section (R|W) and the task's own stack (R|W). Kernel data,
//! the page tables themselves and other tasks' stacks are simply not there,
//! so touching them from U-mode is a page fault.
//!
//! The kernel runs in M-mode, where Sv39 doesn't apply, so it reaches user
//! buffers at their (identical) physical addresses after checking them with
//! `user_can_read` / `user_can_write`.

use crate::sched::MAX_TASKS;
use core::ptr::addr_of_mut;

const PTE_V: u64 = 1 << 0;
const PTE_R: u64 = 1 << 1;
const PTE_W: u64 = 1 << 2;
const PTE_X: u64 = 1 << 3;
const PTE_U: u64 = 1 << 4;
const PTE_A: u64 = 1 << 6;
const PTE_D: u64 = 1 << 7;
const PAGE: usize = 4096;
const SATP_SV39: u64 = 8 << 60;

/// One L0 table covers 2 MiB; the whole image must fit in it.
const IMAGE_BASE: usize = 0x8000_0000;
const IMAGE_LIMIT: usize = IMAGE_BASE + (2 << 20);

#[repr(C, align(4096))]
struct PageTable([u64; 512]);

/// root (L2), L1, L0 for each task.
static mut TABLES: [[PageTable; 3]; MAX_TASKS] = [const { [const { PageTable([0; 512]) }; 3] }; MAX_TASKS];

extern "C" {
    static _text_start: u8;
    static _rx_end: u8;
    static _udata_start: u8;
    static _udata_end: u8;
    static _end: u8;
}

fn sym(s: &u8) -> usize {
    s as *const u8 as usize
}

fn rx() -> (usize, usize) {
    unsafe { (sym(&_text_start), sym(&_rx_end)) }
}

fn udata() -> (usize, usize) {
    unsafe { (sym(&_udata_start), sym(&_udata_end)) }
}

pub fn check_image_fits() {
    let end = unsafe { sym(&_end) };
    assert!(end <= IMAGE_LIMIT, "kernel image ends at {end:#x}, past the single 2 MiB L0 table");
}

/// Build task `pid`'s page table and return its `satp` value.
pub fn build_address_space(pid: usize, stack: (usize, usize)) -> u64 {
    let tables = unsafe { &mut *addr_of_mut!(TABLES[pid]) };
    for t in tables.iter_mut() {
        t.0 = [0; 512];
    }
    let [root, l1, l0] = tables;
    let pa = |t: &PageTable| t as *const PageTable as u64;
    let pointer = |t: &PageTable| (pa(t) >> 12) << 10 | PTE_V;

    // 0x8000_0000 is VPN2 = 2, VPN1 = 0.
    root.0[(IMAGE_BASE >> 30) & 0x1ff] = pointer(l1);
    l1.0[(IMAGE_BASE >> 21) & 0x1ff] = pointer(l0);

    let mut map = |(lo, hi): (usize, usize), perms: u64| {
        for page in (lo..hi).step_by(PAGE) {
            // A and D preset: works whether the hart updates them (our emulator)
            // or faults instead (Svade).
            l0.0[(page >> 12) & 0x1ff] = (page as u64 >> 12) << 10 | perms | PTE_V | PTE_U | PTE_A | PTE_D;
        }
    };
    map(rx(), PTE_R | PTE_X);
    map(udata(), PTE_R | PTE_W);
    map(stack, PTE_R | PTE_W);

    SATP_SV39 | pa(root) >> 12
}

fn inside(ptr: usize, len: usize, (lo, hi): (usize, usize)) -> bool {
    ptr >= lo && ptr.checked_add(len).is_some_and(|end| end <= hi)
}

/// May the task read `[ptr, ptr+len)`? (used for `write(buf)`)
pub fn user_can_read(stack: (usize, usize), ptr: usize, len: usize) -> bool {
    inside(ptr, len, rx()) || inside(ptr, len, udata()) || inside(ptr, len, stack)
}

/// May the task write `[ptr, ptr+len)`? (used for `read(buf)`, `task_info`)
pub fn user_can_write(stack: (usize, usize), ptr: usize, len: usize) -> bool {
    inside(ptr, len, udata()) || inside(ptr, len, stack)
}
