//! virtio-mmio (version 2) block device, as on QEMU virt at 0x1000_1000, IRQ 1.
//!
//! The driver puts requests in a split virtqueue that lives in guest RAM:
//! a descriptor table, an "available" ring (driver -> device) and a "used"
//! ring (device -> driver). Each request is a descriptor chain:
//!
//!   header  { type: u32, reserved: u32, sector: u64 }   device reads
//!   data    512 * n bytes                                in or out
//!   status  1 byte                                       device writes
//!
//! Requests complete instantly when the driver writes QueueNotify; we then
//! raise the interrupt (InterruptStatus bit 0 -> PLIC source 1).

const MAGIC: u32 = 0x7472_6976; // "virt"
const VENDOR_QEMU: u32 = 0x554d_4551;
const DEVICE_BLOCK: u32 = 2;
const QUEUE_NUM_MAX: u32 = 256;
const SECTOR: u64 = 512;

/// VIRTIO_F_VERSION_1 (feature bit 32): this is a modern device.
const FEATURES: u64 = 1 << 32;

const T_IN: u32 = 0; // read from disk
const T_OUT: u32 = 1; // write to disk
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

const DESC_F_NEXT: u16 = 1;

#[derive(Default)]
pub struct VirtioBlk {
    disk: Vec<u8>,
    status: u32,
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    queue_num: u32,
    queue_ready: u32,
    desc: u64,
    avail: u64,
    used: u64,
    last_avail: u16,
    interrupt_status: u32,
    /// Set by a QueueNotify write; the bus then calls `process` with RAM.
    pub notified: bool,
    pub requests: u64,
}

/// Guest RAM as seen by the device (DMA).
pub struct Ram<'a> {
    pub mem: &'a mut [u8],
    pub base: u64,
}

impl Ram<'_> {
    fn slice(&mut self, addr: u64, len: u64) -> Option<&mut [u8]> {
        let off = addr.checked_sub(self.base)? as usize;
        self.mem.get_mut(off..off.checked_add(len as usize)?)
    }
    fn read<const N: usize>(&mut self, addr: u64) -> Option<[u8; N]> {
        self.slice(addr, N as u64).map(|s| s.try_into().unwrap())
    }
    fn u16(&mut self, a: u64) -> Option<u16> {
        self.read(a).map(u16::from_le_bytes)
    }
    fn u32(&mut self, a: u64) -> Option<u32> {
        self.read(a).map(u32::from_le_bytes)
    }
    fn u64(&mut self, a: u64) -> Option<u64> {
        self.read(a).map(u64::from_le_bytes)
    }
    fn write(&mut self, addr: u64, bytes: &[u8]) -> Option<()> {
        self.slice(addr, bytes.len() as u64)?.copy_from_slice(bytes);
        Some(())
    }
}

#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

impl VirtioBlk {
    pub fn attach(&mut self, image: Vec<u8>) {
        self.disk = image;
    }

    pub fn image(&self) -> &[u8] {
        &self.disk
    }

    pub fn present(&self) -> bool {
        !self.disk.is_empty()
    }

    pub fn irq_line(&self) -> bool {
        self.interrupt_status != 0
    }

    fn reset(&mut self) {
        let disk = std::mem::take(&mut self.disk);
        let requests = self.requests;
        *self = VirtioBlk { disk, requests, ..Default::default() };
    }

    pub fn read(&self, offset: u64) -> u32 {
        let capacity = self.disk.len() as u64 / SECTOR;
        match offset {
            0x000 => MAGIC,
            0x004 => 2, // version
            // With no image attached, report "no device" like an empty slot.
            0x008 => if self.present() { DEVICE_BLOCK } else { 0 },
            0x00c => VENDOR_QEMU,
            0x010 => (FEATURES >> (32 * (self.device_features_sel & 1))) as u32,
            0x034 => if self.queue_sel == 0 { QUEUE_NUM_MAX } else { 0 },
            0x044 => self.queue_ready,
            0x060 => self.interrupt_status,
            0x070 => self.status,
            0x0fc => 0, // config generation
            0x100 => capacity as u32,
            0x104 => (capacity >> 32) as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u64, value: u32) {
        let set_lo = |r: &mut u64| *r = (*r & !0xffff_ffff) | value as u64;
        let set_hi = |r: &mut u64| *r = (*r & 0xffff_ffff) | (value as u64) << 32;
        match offset {
            0x014 => self.device_features_sel = value,
            0x020 => {
                let shift = 32 * (self.driver_features_sel & 1);
                self.driver_features = (self.driver_features & !(0xffff_ffff << shift)) | (value as u64) << shift;
            }
            0x024 => self.driver_features_sel = value,
            0x030 => self.queue_sel = value,
            0x038 => self.queue_num = value.min(QUEUE_NUM_MAX),
            0x044 => self.queue_ready = value & 1,
            0x050 => self.notified = value == 0,
            0x064 => self.interrupt_status &= !value,
            0x070 => {
                if value == 0 {
                    self.reset();
                } else {
                    self.status = value;
                }
            }
            0x080 => set_lo(&mut self.desc),
            0x084 => set_hi(&mut self.desc),
            0x090 => set_lo(&mut self.avail),
            0x094 => set_hi(&mut self.avail),
            0x0a0 => set_lo(&mut self.used),
            0x0a4 => set_hi(&mut self.used),
            _ => {}
        }
    }

    fn desc(&self, ram: &mut Ram, i: u16) -> Option<Desc> {
        let a = self.desc + 16 * i as u64;
        Some(Desc { addr: ram.u64(a)?, len: ram.u32(a + 8)?, flags: ram.u16(a + 12)?, next: ram.u16(a + 14)? })
    }

    /// Serve every request the driver has made available since last time.
    pub fn process(&mut self, ram: &mut Ram) {
        self.notified = false;
        if self.queue_ready == 0 || self.queue_num == 0 {
            return;
        }
        let num = self.queue_num as u16;
        let Some(avail_idx) = ram.u16(self.avail + 2) else { return };
        while self.last_avail != avail_idx {
            let slot = self.avail + 4 + 2 * (self.last_avail % num) as u64;
            let Some(head) = ram.u16(slot) else { return };
            let written = self.serve(ram, head).unwrap_or(0);

            // Publish it in the used ring.
            let Some(used_idx) = ram.u16(self.used + 2) else { return };
            let elem = self.used + 4 + 8 * (used_idx % num) as u64;
            let mut e = [0u8; 8];
            e[..4].copy_from_slice(&(head as u32).to_le_bytes());
            e[4..].copy_from_slice(&written.to_le_bytes());
            ram.write(elem, &e);
            ram.write(self.used + 2, &used_idx.wrapping_add(1).to_le_bytes());

            self.last_avail = self.last_avail.wrapping_add(1);
            self.requests += 1;
        }
        self.interrupt_status |= 1; // "used buffer notification"
    }

    /// Execute one request chain. Returns bytes written into guest memory.
    fn serve(&mut self, ram: &mut Ram, head: u16) -> Option<u32> {
        // Collect the chain (bounded, so a malicious loop can't hang us).
        let mut chain = Vec::with_capacity(3);
        let mut i = head;
        loop {
            let d = self.desc(ram, i)?;
            chain.push(d);
            if d.flags & DESC_F_NEXT == 0 || chain.len() > self.queue_num as usize {
                break;
            }
            i = d.next;
        }
        if chain.len() < 2 {
            return None;
        }
        let header = chain[0];
        let status = *chain.last().unwrap();
        let data = &chain[1..chain.len() - 1];
        let kind = ram.u32(header.addr)?;
        let sector = ram.u64(header.addr + 8)?;

        let mut pos = sector.checked_mul(SECTOR)?;
        let mut written = 0u32;
        let result = match kind {
            T_IN | T_OUT => {
                let mut ok = true;
                for d in data {
                    let end = pos + d.len as u64;
                    if end > self.disk.len() as u64 {
                        ok = false;
                        break;
                    }
                    let range = pos as usize..end as usize;
                    if kind == T_IN {
                        ram.write(d.addr, &self.disk[range])?;
                        written += d.len;
                    } else {
                        let src = ram.slice(d.addr, d.len as u64)?;
                        self.disk[range].copy_from_slice(src);
                    }
                    pos = end;
                }
                if ok { S_OK } else { S_IOERR }
            }
            T_FLUSH => S_OK,
            T_GET_ID => {
                let id = b"riscv-emu-disk\0\0\0\0\0\0";
                if let Some(d) = data.first() {
                    let n = (d.len as usize).min(id.len());
                    ram.write(d.addr, &id[..n])?;
                    written += n as u32;
                }
                S_OK
            }
            _ => S_UNSUPP,
        };
        ram.write(status.addr, &[result])?;
        Some(written + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x8000_0000;
    const DESC: u64 = BASE + 0x1000;
    const AVAIL: u64 = BASE + 0x2000;
    const USED: u64 = BASE + 0x3000;
    const HDR: u64 = BASE + 0x4000;
    const BUF: u64 = BASE + 0x5000;
    const STATUS: u64 = BASE + 0x6000;

    fn w(ram: &mut Ram, a: u64, bytes: &[u8]) {
        ram.write(a, bytes).unwrap();
    }

    /// Driver side: set up queue 0 like xv6 does and submit one 3-descriptor request.
    fn submit(dev: &mut VirtioBlk, ram: &mut Ram, kind: u32, sector: u64, data_flags: u16) {
        for (reg, v) in [(0x030, 0), (0x038, 8), (0x080, DESC as u32), (0x090, AVAIL as u32), (0x0a0, USED as u32), (0x044, 1)] {
            dev.write(reg, v);
        }
        let mut hdr = [0u8; 16];
        hdr[..4].copy_from_slice(&kind.to_le_bytes());
        hdr[8..].copy_from_slice(&sector.to_le_bytes());
        w(ram, HDR, &hdr);
        let desc = |addr: u64, len: u32, flags: u16, next: u16| {
            let mut d = [0u8; 16];
            d[..8].copy_from_slice(&addr.to_le_bytes());
            d[8..12].copy_from_slice(&len.to_le_bytes());
            d[12..14].copy_from_slice(&flags.to_le_bytes());
            d[14..].copy_from_slice(&next.to_le_bytes());
            d
        };
        w(ram, DESC, &desc(HDR, 16, DESC_F_NEXT, 1));
        w(ram, DESC + 16, &desc(BUF, 1024, DESC_F_NEXT | data_flags, 2));
        w(ram, DESC + 32, &desc(STATUS, 1, 2, 0));
        let idx = ram.u16(AVAIL + 2).unwrap();
        w(ram, AVAIL + 4 + 2 * (idx % 8) as u64, &0u16.to_le_bytes());
        w(ram, AVAIL + 2, &idx.wrapping_add(1).to_le_bytes());
        dev.write(0x050, 0); // notify queue 0
        assert!(dev.notified);
        dev.process(ram);
    }

    fn setup() -> (VirtioBlk, Vec<u8>) {
        let mut dev = VirtioBlk::default();
        let image: Vec<u8> = (0..8 * 512u32).map(|i| (i / 512) as u8 + 1).collect(); // sector n = byte n+1
        dev.attach(image);
        (dev, vec![0u8; 0x8000])
    }

    #[test]
    fn identifies_as_a_qemu_virtio_block_device() {
        let (dev, _) = setup();
        assert_eq!(dev.read(0x000), 0x7472_6976);
        assert_eq!(dev.read(0x004), 2);
        assert_eq!(dev.read(0x008), 2);
        assert_eq!(dev.read(0x00c), 0x554d_4551);
        assert_eq!(dev.read(0x100), 8, "capacity in sectors");
    }

    #[test]
    fn read_request_copies_sectors_and_completes() {
        let (mut dev, mut mem) = setup();
        let mut ram = Ram { mem: &mut mem, base: BASE };
        submit(&mut dev, &mut ram, T_IN, 2, 2 /* device writes */);
        assert_eq!(ram.slice(BUF, 1024).unwrap()[..2], [3, 3]);
        assert_eq!(ram.slice(BUF + 512, 1).unwrap()[0], 4);
        assert_eq!(ram.slice(STATUS, 1).unwrap()[0], S_OK);
        assert_eq!(ram.u16(USED + 2), Some(1), "used idx advanced");
        assert_eq!(ram.u32(USED + 4), Some(0), "used elem id = chain head");
        assert_eq!(ram.u32(USED + 8), Some(1025), "bytes written incl. status");
        assert!(dev.irq_line());
        dev.write(0x064, 1); // ack
        assert!(!dev.irq_line());
    }

    #[test]
    fn write_request_updates_the_image() {
        let (mut dev, mut mem) = setup();
        let mut ram = Ram { mem: &mut mem, base: BASE };
        ram.slice(BUF, 1024).unwrap().fill(0xab);
        submit(&mut dev, &mut ram, T_OUT, 5, 0);
        assert_eq!(dev.image()[5 * 512], 0xab);
        assert_eq!(dev.image()[7 * 512 - 1], 0xab);
        assert_eq!(dev.image()[7 * 512], 8, "sector 7 untouched");
    }

    #[test]
    fn out_of_range_sector_is_an_io_error() {
        let (mut dev, mut mem) = setup();
        let mut ram = Ram { mem: &mut mem, base: BASE };
        submit(&mut dev, &mut ram, T_IN, 7, 2); // 2 sectors from 7 runs past the end
        assert_eq!(ram.slice(STATUS, 1).unwrap()[0], S_IOERR);
    }

    #[test]
    fn status_zero_resets_but_keeps_the_disk() {
        let (mut dev, _) = setup();
        dev.write(0x070, 0xf);
        dev.write(0x044, 1);
        dev.write(0x070, 0);
        assert_eq!(dev.read(0x070), 0);
        assert_eq!(dev.read(0x044), 0);
        assert_eq!(dev.read(0x100), 8);
    }
}
