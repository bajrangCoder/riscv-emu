//! A minimal polled virtio-mmio driver: one buffer in flight per queue slot.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

const BASE: usize = 0x1000_1000;
const SLOTS: usize = 8;
const N: usize = 8;
const BUF: usize = 1536;

#[repr(C, align(4096))]
pub struct Queue {
    desc: [(u64, u32, u16, u16); N],
    avail: [u16; 2 + N],
    used_flags: u16,
    used_idx: u16,
    used: [(u32, u32); N],
    buffers: [[u8; BUF]; N],
    /// How many completions we have consumed.
    seen: u16,
}

impl Queue {
    pub const fn new() -> Self {
        Queue {
            desc: [(0, 0, 0, 0); N],
            avail: [0; 2 + N],
            used_flags: 0,
            used_idx: 0,
            used: [(0, 0); N],
            buffers: [[0; BUF]; N],
            seen: 0,
        }
    }
}

pub struct Device {
    base: usize,
}

impl Device {
    /// The `nth` virtio device with this id, in slot order.
    pub fn find(id: u32, nth: usize) -> Option<Device> {
        (0..SLOTS)
            .map(|slot| Device { base: BASE + slot * 0x1000 })
            .filter(|d| d.read(0x000) == 0x7472_6976 && d.read(0x004) == 2 && d.read(0x008) == id)
            .nth(nth)
    }

    fn read(&self, reg: usize) -> u32 {
        unsafe { read_volatile((self.base + reg) as *const u32) }
    }
    fn write(&self, reg: usize, v: u32) {
        unsafe { write_volatile((self.base + reg) as *mut u32, v) }
    }

    pub fn config_byte(&self, at: usize) -> u8 {
        unsafe { read_volatile((self.base + 0x100 + at) as *const u8) }
    }

    pub fn init(&self, queues: &mut [&mut Queue]) {
        self.write(0x070, 0); // reset
        self.write(0x070, 1 | 2); // acknowledge, driver
        for (sel, features) in [(0, 0), (1, 1)] {
            self.write(0x024, sel);
            self.write(0x020, features); // only VIRTIO_F_VERSION_1
        }
        self.write(0x070, 1 | 2 | 8); // features ok
        for (i, q) in queues.iter_mut().enumerate() {
            self.write(0x030, i as u32);
            self.write(0x038, N as u32);
            for (reg, addr) in [
                (0x080, q.desc.as_ptr() as u64),
                (0x090, q.avail.as_ptr() as u64),
                (0x0a0, &q.used_flags as *const u16 as u64),
            ] {
                self.write(reg, addr as u32);
                self.write(reg + 4, (addr >> 32) as u32);
            }
            self.write(0x044, 1);
        }
        self.write(0x070, 1 | 2 | 4 | 8); // driver ok
    }

    fn submit(&self, index: u32, q: &mut Queue, slot: usize, len: usize, device_writes: bool) {
        q.desc[slot] = (q.buffers[slot].as_ptr() as u64, len as u32, if device_writes { 2 } else { 0 }, 0);
        let idx = q.avail[1];
        q.avail[2 + idx as usize % N] = slot as u16;
        fence(Ordering::SeqCst);
        unsafe { write_volatile(&mut q.avail[1], idx.wrapping_add(1)) };
        fence(Ordering::SeqCst);
        self.write(0x050, index);
    }

    /// Hand every buffer to the device for receiving.
    pub fn fill(&self, index: u32, q: &mut Queue) {
        for slot in 0..N {
            self.submit(index, q, slot, BUF, true);
        }
    }

    /// Pass one received buffer to `f`, then give it back. False if none.
    pub fn receive(&self, index: u32, q: &mut Queue, mut f: impl FnMut(&[u8])) -> bool {
        if unsafe { read_volatile(&q.used_idx) } == q.seen {
            return false;
        }
        fence(Ordering::SeqCst);
        let (slot, len) = unsafe { read_volatile(&q.used[q.seen as usize % N]) };
        q.seen = q.seen.wrapping_add(1);
        self.write(0x064, self.read(0x060));
        f(&q.buffers[slot as usize][..len as usize]);
        self.submit(index, q, slot as usize, BUF, true);
        true
    }

    pub fn send(&self, index: u32, q: &mut Queue, parts: &[&[u8]]) {
        let slot = q.avail[1] as usize % N;
        let mut len = 0;
        for p in parts {
            q.buffers[slot][len..len + p.len()].copy_from_slice(p);
            len += p.len();
        }
        self.submit(index, q, slot, len, false);
        while unsafe { read_volatile(&q.used_idx) } != q.avail[1] {}
    }
}
