//! virtio block device. Each request is a descriptor chain:
//!
//!   header  { type: u32, reserved: u32, sector: u64 }   device reads
//!   data    512 * n bytes                                in or out
//!   status  1 byte                                       device writes

use super::virtio::{Chain, Device, Ram};

const SECTOR: u64 = 512;
const HEADER: usize = 16;
const F_FLUSH: u64 = 1 << 9;

const T_IN: u32 = 0; // read from disk
const T_OUT: u32 = 1; // write to disk
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

#[derive(Default)]
pub struct Block {
    pub image: Vec<u8>,
}

impl Block {
    fn range(&self, sector: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = sector.checked_mul(SECTOR)? as usize;
        let end = start.checked_add(len)?;
        (end <= self.image.len()).then_some(start..end)
    }
}

impl Device for Block {
    const ID: u32 = 2;
    const QUEUES: usize = 1;

    fn present(&self) -> bool {
        !self.image.is_empty()
    }

    fn features(&self) -> u64 {
        F_FLUSH
    }

    fn config(&self) -> Vec<u8> {
        (self.image.len() as u64 / SECTOR).to_le_bytes().to_vec() // capacity in sectors
    }

    fn serve(&mut self, _queue: usize, chain: &Chain, ram: &mut Ram) -> u32 {
        let Some(sent) = chain.read_all(ram).filter(|b| b.len() >= HEADER) else { return 0 };
        // The status byte is the last writable byte; the rest is for data.
        let Some(room) = chain.writable_len().checked_sub(1) else { return 0 };
        let kind = u32::from_le_bytes(sent[..4].try_into().unwrap());
        let sector = u64::from_le_bytes(sent[8..16].try_into().unwrap());

        let mut reply = vec![0u8; room];
        let status = match kind {
            T_IN => match self.range(sector, room) {
                Some(r) => {
                    reply.copy_from_slice(&self.image[r]);
                    S_OK
                }
                None => S_IOERR,
            },
            T_OUT => match self.range(sector, sent.len() - HEADER) {
                Some(r) => {
                    self.image[r].copy_from_slice(&sent[HEADER..]);
                    S_OK
                }
                None => S_IOERR,
            },
            T_FLUSH => S_OK,
            T_GET_ID => {
                let id = b"riscv-emu-disk";
                let n = id.len().min(room);
                reply[..n].copy_from_slice(&id[..n]);
                S_OK
            }
            _ => S_UNSUPP,
        };
        reply.push(status);
        chain.write_all(ram, &reply)
    }
}

#[cfg(test)]
mod tests {
    use super::super::virtio::{testing::*, Virtio};
    use super::*;
    use crate::bus::CodePages;

    const HDR: u64 = DATA;
    const BUF: u64 = DATA + 0x1000;
    const STATUS: u64 = DATA + 0x2000;

    fn submit(dev: &mut Virtio<Block>, ram: &mut Ram, kind: u32, sector: u64) {
        enable_queue(dev, 0);
        ram.write(HDR, &kind.to_le_bytes()).unwrap();
        ram.write(HDR + 8, &sector.to_le_bytes()).unwrap();
        offer(ram, 0, &[(HDR, 16, false), (BUF, 1024, kind == T_IN), (STATUS, 1, true)]);
        dev.write(0x050, 4, 0); // notify queue 0
        assert!(dev.notified);
        dev.process(ram);
    }

    /// An 8-sector disk where sector n is filled with n + 1.
    fn setup() -> (Virtio<Block>, Vec<u8>) {
        let mut dev = Virtio::<Block>::default();
        dev.dev.image = (0..8 * 512u32).map(|i| (i / 512) as u8 + 1).collect();
        (dev, vec![0u8; 0x1_0000])
    }

    #[test]
    fn identifies_as_a_qemu_virtio_block_device() {
        let (dev, _) = setup();
        assert_eq!(dev.read(0x000, 4), 0x7472_6976);
        assert_eq!(dev.read(0x004, 4), 2);
        assert_eq!(dev.read(0x008, 4), 2);
        assert_eq!(dev.read(0x00c, 4), 0x554d_4551);
        assert_eq!(dev.read(0x100, 8), 8, "capacity in sectors");
        assert_eq!(Virtio::<Block>::default().read(0x008, 4), 0, "no disk: empty slot");
    }

    #[test]
    fn read_request_copies_sectors_and_completes() {
        let (mut dev, mut mem) = setup();
        let mut code = CodePages::new(mem.len());
        let mut ram = Ram { mem: &mut mem, code: &mut code, base: BASE };
        submit(&mut dev, &mut ram, T_IN, 2);
        assert_eq!(ram.slice(BUF, 1024).unwrap()[..2], [3, 3]);
        assert_eq!(ram.slice(BUF + 512, 1).unwrap()[0], 4);
        assert_eq!(ram.slice(STATUS, 1).unwrap()[0], S_OK);
        assert_eq!(used(&mut ram, 0), (1, 1025), "bytes written incl. status");
        assert!(dev.irq_line());
        dev.write(0x064, 4, 1); // ack
        assert!(!dev.irq_line());
    }

    #[test]
    fn write_request_updates_the_image() {
        let (mut dev, mut mem) = setup();
        let mut code = CodePages::new(mem.len());
        let mut ram = Ram { mem: &mut mem, code: &mut code, base: BASE };
        ram.slice(BUF, 1024).unwrap().fill(0xab);
        submit(&mut dev, &mut ram, T_OUT, 5);
        assert_eq!(dev.dev.image[5 * 512], 0xab);
        assert_eq!(dev.dev.image[7 * 512 - 1], 0xab);
        assert_eq!(dev.dev.image[7 * 512], 8, "sector 7 untouched");
    }

    #[test]
    fn out_of_range_sector_is_an_io_error() {
        let (mut dev, mut mem) = setup();
        let mut code = CodePages::new(mem.len());
        let mut ram = Ram { mem: &mut mem, code: &mut code, base: BASE };
        submit(&mut dev, &mut ram, T_IN, 7); // 2 sectors from 7 runs past the end
        assert_eq!(ram.slice(STATUS, 1).unwrap()[0], S_IOERR);
    }

    #[test]
    fn status_zero_resets_but_keeps_the_disk() {
        let (mut dev, _) = setup();
        dev.write(0x070, 4, 0xf);
        dev.write(0x044, 4, 1);
        dev.write(0x070, 4, 0);
        assert_eq!(dev.read(0x070, 4), 0);
        assert_eq!(dev.read(0x044, 4), 0);
        assert_eq!(dev.read(0x100, 8), 8);
    }
}
