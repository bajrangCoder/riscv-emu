//! virtio-mmio (version 2) transport, shared by every virtio device.
//!
//! A driver talks to a device through split virtqueues in guest RAM: a
//! descriptor table, an "available" ring (driver -> device) and a "used"
//! ring (device -> driver). Each request is a chain of descriptors, some
//! readable and some writable by the device.
//!
//! [`Virtio`] handles registers, feature negotiation and the rings.
//! A [`Device`] only sees complete [`Chain`]s.

use crate::bus::CodePages;

const MAGIC: u32 = 0x7472_6976; // "virt"
const VENDOR_QEMU: u32 = 0x554d_4551;
const QUEUE_NUM_MAX: u32 = 256;
const CONFIG: u64 = 0x100;
/// VIRTIO_F_VERSION_1: a modern (non-transitional) device.
const VERSION_1: u64 = 1 << 32;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

/// Guest RAM as seen by a device (DMA). Out-of-range accesses return `None`.
pub struct Ram<'a> {
    pub mem: &'a mut [u8],
    pub code: &'a mut CodePages,
    pub base: u64,
}

impl Ram<'_> {
    pub fn slice(&mut self, addr: u64, len: u64) -> Option<&mut [u8]> {
        let off = addr.checked_sub(self.base)? as usize;
        self.mem.get_mut(off..off.checked_add(len as usize)?)
    }
    fn read<const N: usize>(&mut self, addr: u64) -> Option<[u8; N]> {
        self.slice(addr, N as u64).map(|s| s.try_into().unwrap())
    }
    pub fn u16(&mut self, a: u64) -> Option<u16> {
        self.read(a).map(u16::from_le_bytes)
    }
    pub fn u32(&mut self, a: u64) -> Option<u32> {
        self.read(a).map(u32::from_le_bytes)
    }
    pub fn u64(&mut self, a: u64) -> Option<u64> {
        self.read(a).map(u64::from_le_bytes)
    }
    pub fn write(&mut self, addr: u64, bytes: &[u8]) -> Option<()> {
        if bytes.is_empty() {
            return Some(());
        }
        self.slice(addr, bytes.len() as u64)?.copy_from_slice(bytes);
        self.code.written((addr - self.base) as usize, bytes.len());
        Some(())
    }
}

/// One request: `(address, length)` buffers in chain order.
#[derive(Default)]
pub struct Chain {
    pub readable: Vec<(u64, u32)>,
    pub writable: Vec<(u64, u32)>,
}

impl Chain {
    /// Everything the driver sent, concatenated.
    pub fn read_all(&self, ram: &mut Ram) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for &(addr, len) in &self.readable {
            out.extend_from_slice(ram.slice(addr, len as u64)?);
        }
        Some(out)
    }

    pub fn writable_len(&self) -> usize {
        self.writable.iter().map(|b| b.1 as usize).sum()
    }

    /// Scatter `data` over the writable buffers. Returns the bytes written.
    pub fn write_all(&self, ram: &mut Ram, mut data: &[u8]) -> u32 {
        let mut written = 0;
        for &(addr, len) in &self.writable {
            let n = data.len().min(len as usize);
            if n == 0 || ram.write(addr, &data[..n]).is_none() {
                break;
            }
            data = &data[n..];
            written += n as u32;
        }
        written
    }
}

pub trait Device {
    const ID: u32;
    const QUEUES: usize;

    /// Whether the slot is populated; an empty slot reports device id 0.
    fn present(&self) -> bool {
        true
    }
    fn features(&self) -> u64 {
        0
    }
    /// The device-specific configuration space.
    fn config(&self) -> Vec<u8> {
        Vec::new()
    }
    fn write_config(&mut self, _offset: usize, _value: u8) {}
    /// Whether `serve` could complete a chain on this queue now. Receive
    /// queues return false until there is something to deliver.
    fn ready(&self, _queue: usize) -> bool {
        true
    }
    /// Handle one chain. Returns the bytes written into guest memory.
    fn serve(&mut self, queue: usize, chain: &Chain, ram: &mut Ram) -> u32;
}

#[derive(Default, Clone, Copy)]
struct Queue {
    num: u32,
    ready: u32,
    desc: u64,
    avail: u64,
    used: u64,
    last_avail: u16,
}

#[derive(Default)]
pub struct Virtio<D> {
    pub dev: D,
    status: u32,
    device_features_sel: u32,
    driver_features_sel: u32,
    queue_sel: usize,
    queues: [Queue; 2],
    interrupt_status: u32,
    /// The driver rang a doorbell; the bus then calls `process` with RAM.
    pub notified: bool,
    pub requests: u64,
}

impl<D: Device + Default> Virtio<D> {
    pub fn new(dev: D) -> Self {
        Virtio { dev, ..Default::default() }
    }
}

impl<D: Device> Virtio<D> {
    pub fn irq_line(&self) -> bool {
        self.interrupt_status != 0
    }

    fn reset(&mut self) {
        self.status = 0;
        self.device_features_sel = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.queues = Default::default();
        self.interrupt_status = 0;
        self.notified = false;
    }

    pub fn read(&self, offset: u64, size: u8) -> u64 {
        if offset >= CONFIG {
            let config = self.dev.config();
            let at = (offset - CONFIG) as usize;
            return (0..size as usize).fold(0, |v, i| v | (config.get(at + i).copied().unwrap_or(0) as u64) << (8 * i));
        }
        let queue = (self.queue_sel < D::QUEUES).then(|| self.queues[self.queue_sel]);
        let features = self.dev.features() | VERSION_1;
        (match offset {
            0x000 => MAGIC,
            0x004 => 2, // version
            0x008 => {
                if self.dev.present() {
                    D::ID
                } else {
                    0
                }
            }
            0x00c => VENDOR_QEMU,
            0x010 => {
                if self.device_features_sel < 2 {
                    (features >> (32 * self.device_features_sel)) as u32
                } else {
                    0
                }
            }
            0x034 => {
                if queue.is_some() {
                    QUEUE_NUM_MAX
                } else {
                    0
                }
            }
            0x044 => queue.map_or(0, |q| q.ready),
            0x060 => self.interrupt_status,
            0x070 => self.status,
            0x0b0..=0x0bc => u32::MAX, // no shared memory regions
            _ => 0,
        }) as u64
    }

    pub fn write(&mut self, offset: u64, size: u8, value: u64) {
        if offset >= CONFIG {
            for i in 0..size as usize {
                self.dev.write_config((offset - CONFIG) as usize + i, (value >> (8 * i)) as u8);
            }
            return;
        }
        let value = value as u32;
        let lo = |r: u64| (r & !0xffff_ffff) | value as u64;
        let hi = |r: u64| (r & 0xffff_ffff) | (value as u64) << 32;
        match offset {
            0x014 => self.device_features_sel = value,
            0x024 => self.driver_features_sel = value,
            0x030 => self.queue_sel = value as usize,
            0x050 => self.notified = true,
            0x064 => self.interrupt_status &= !value,
            0x070 if value == 0 => self.reset(),
            0x070 => self.status = value,
            _ if self.queue_sel < D::QUEUES => {
                let q = &mut self.queues[self.queue_sel];
                match offset {
                    0x038 => q.num = value.min(QUEUE_NUM_MAX),
                    0x044 => q.ready = value & 1,
                    0x080 => q.desc = lo(q.desc),
                    0x084 => q.desc = hi(q.desc),
                    0x090 => q.avail = lo(q.avail),
                    0x094 => q.avail = hi(q.avail),
                    0x0a0 => q.used = lo(q.used),
                    0x0a4 => q.used = hi(q.used),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Serve every chain the device can complete now. Called after a
    /// doorbell, and by the host after giving the device something to deliver.
    pub fn process(&mut self, ram: &mut Ram) {
        self.notified = false;
        // Serving one queue can give another something to do (a network
        // reply), so keep going until a full pass makes no progress.
        loop {
            let before = self.requests;
            for i in 0..D::QUEUES {
                while self.queues[i].ready != 0 && self.queues[i].num != 0 && self.dev.ready(i) {
                    if self.serve_one(i, ram).is_none() {
                        break;
                    }
                    self.interrupt_status |= 1; // used buffer notification
                }
            }
            if self.requests == before {
                break;
            }
        }
    }

    /// Take one chain off queue `i`, or `None` if the driver has offered none.
    fn serve_one(&mut self, i: usize, ram: &mut Ram) -> Option<()> {
        let q = self.queues[i];
        if ram.u16(q.avail + 2)? == q.last_avail {
            return None;
        }
        let slot = |idx: u16| (idx % q.num as u16) as u64;
        let head = ram.u16(q.avail + 4 + 2 * slot(q.last_avail))?;

        let mut chain = Chain::default();
        let mut next = head;
        for _ in 0..q.num {
            // bounded, so a looping chain can't hang us
            let d = q.desc + 16 * next as u64;
            let (addr, len, flags) = (ram.u64(d)?, ram.u32(d + 8)?, ram.u16(d + 12)?);
            let side = if flags & DESC_F_WRITE != 0 { &mut chain.writable } else { &mut chain.readable };
            side.push((addr, len));
            if flags & DESC_F_NEXT == 0 {
                break;
            }
            next = ram.u16(d + 14)?;
        }

        let written = self.dev.serve(i, &chain, ram);
        let used_idx = ram.u16(q.used + 2)?;
        let elem = q.used + 4 + 8 * slot(used_idx);
        ram.write(elem, &(head as u32).to_le_bytes())?;
        ram.write(elem + 4, &written.to_le_bytes())?;
        ram.write(q.used + 2, &used_idx.wrapping_add(1).to_le_bytes())?;
        self.queues[i].last_avail = q.last_avail.wrapping_add(1);
        self.requests += 1;
        Some(())
    }
}

/// Driver-side helpers for device unit tests.
#[cfg(test)]
pub mod testing {
    use super::*;

    pub const BASE: u64 = 0x8000_0000;
    pub const DATA: u64 = BASE + 0x8000;

    /// Set up queue `q` the way a driver does, with its rings in low RAM.
    pub fn enable_queue<D: Device>(v: &mut Virtio<D>, q: u32) {
        let ring = (BASE + 0x2000 * q as u64) as u32;
        for (reg, val) in
            [(0x030, q), (0x038, 8), (0x080, ring), (0x090, ring + 0x400), (0x0a0, ring + 0x800), (0x044, 1)]
        {
            v.write(reg, 4, val as u64);
        }
    }

    /// Offer one chain of `(addr, len, device_writes)` buffers on queue `q`.
    pub fn offer(ram: &mut Ram, q: u32, bufs: &[(u64, u32, bool)]) {
        let ring = BASE + 0x2000 * q as u64;
        for (i, &(addr, len, w)) in bufs.iter().enumerate() {
            let d = ring + 16 * i as u64;
            let flags = if w { DESC_F_WRITE } else { 0 } | if i + 1 < bufs.len() { DESC_F_NEXT } else { 0 };
            ram.write(d, &addr.to_le_bytes()).unwrap();
            ram.write(d + 8, &len.to_le_bytes()).unwrap();
            ram.write(d + 12, &flags.to_le_bytes()).unwrap();
            ram.write(d + 14, &(i as u16 + 1).to_le_bytes()).unwrap();
        }
        let idx = ram.u16(ring + 0x402).unwrap();
        ram.write(ring + 0x404 + 2 * (idx % 8) as u64, &0u16.to_le_bytes()).unwrap();
        ram.write(ring + 0x402, &idx.wrapping_add(1).to_le_bytes()).unwrap();
    }

    /// `(used index, bytes written by the last completion)` of queue `q`.
    pub fn used(ram: &mut Ram, q: u32) -> (u16, u32) {
        let used = BASE + 0x2000 * q as u64 + 0x800;
        let idx = ram.u16(used + 2).unwrap();
        let last = idx.wrapping_sub(1) % 8;
        (idx, ram.u32(used + 4 + 8 * last as u64 + 4).unwrap())
    }
}
