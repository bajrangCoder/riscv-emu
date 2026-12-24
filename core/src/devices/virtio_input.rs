//! virtio input: a keyboard and an absolute pointer ("tablet").
//!
//! Events are Linux evdev events, `{ type: u16, code: u16, value: u32 }`,
//! delivered one per buffer on queue 0. The driver learns what a device can
//! do by writing select/subsel in config space and reading back a bitmap.

use super::virtio::{Chain, Device, Ram};
use std::collections::VecDeque;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const BTN_LEFT: u16 = 0x110;
/// Pointer coordinates run from 0 to this on both axes.
pub const ABS_MAX: u32 = 0x7fff;

const CFG_ID_NAME: u8 = 0x01;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;

/// Undelivered events are dropped beyond this (no driver is listening).
const MAX_QUEUED: usize = 256;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Keyboard,
    Tablet,
}

#[derive(Default)]
pub struct Input {
    pub kind: Kind,
    select: u8,
    subsel: u8,
    events: VecDeque<(u16, u16, u32)>,
}

fn bitmap(codes: impl Iterator<Item = u16>) -> Vec<u8> {
    let mut bits = vec![0u8; 128];
    let mut len = 0;
    for c in codes {
        bits[c as usize / 8] |= 1 << (c % 8);
        len = len.max(c as usize / 8 + 1);
    }
    bits.truncate(len);
    bits
}

impl Input {
    pub fn new(kind: Kind) -> Self {
        Input { kind, ..Default::default() }
    }

    /// Queue a group of events followed by the SYN that commits them.
    pub fn push(&mut self, events: &[(u16, u16, u32)]) {
        if self.events.len() + events.len() < MAX_QUEUED {
            self.events.extend(events);
            self.events.push_back((EV_SYN, 0, 0));
        }
    }

    fn selected(&self) -> Vec<u8> {
        match (self.select, self.subsel as u16, self.kind) {
            (CFG_ID_NAME, 0, Kind::Keyboard) => b"riscv-emu keyboard".to_vec(),
            (CFG_ID_NAME, 0, Kind::Tablet) => b"riscv-emu tablet".to_vec(),
            (CFG_EV_BITS, EV_KEY, Kind::Keyboard) => bitmap(1..128),
            (CFG_EV_BITS, EV_KEY, Kind::Tablet) => bitmap(BTN_LEFT..BTN_LEFT + 3),
            (CFG_EV_BITS, EV_ABS, Kind::Tablet) => bitmap(ABS_X..=ABS_Y),
            (CFG_ABS_INFO, ABS_X | ABS_Y, Kind::Tablet) => {
                // min, max, fuzz, flat, resolution
                [0, ABS_MAX, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect()
            }
            _ => Vec::new(),
        }
    }
}

impl Device for Input {
    const ID: u32 = 18;
    const QUEUES: usize = 2; // events, status (LEDs)

    fn config(&self) -> Vec<u8> {
        let data = self.selected();
        let mut c = vec![self.select, self.subsel, data.len() as u8, 0, 0, 0, 0, 0];
        c.extend(data);
        c
    }

    fn write_config(&mut self, offset: usize, value: u8) {
        match offset {
            0 => self.select = value,
            1 => self.subsel = value,
            _ => {}
        }
    }

    fn ready(&self, queue: usize) -> bool {
        queue != 0 || !self.events.is_empty()
    }

    fn serve(&mut self, queue: usize, chain: &Chain, ram: &mut Ram) -> u32 {
        if queue != 0 {
            return 0; // LED changes: nothing to light up
        }
        let Some((kind, code, value)) = self.events.pop_front() else { return 0 };
        let mut e = [0u8; 8];
        e[..2].copy_from_slice(&kind.to_le_bytes());
        e[2..4].copy_from_slice(&code.to_le_bytes());
        e[4..].copy_from_slice(&value.to_le_bytes());
        chain.write_all(ram, &e)
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::CodePages;
    use super::super::virtio::{testing::*, Virtio};
    use super::*;

    #[test]
    fn events_wait_for_buffers_and_arrive_in_order() {
        let mut v = Virtio::new(Input::new(Kind::Keyboard));
        let mut mem = vec![0u8; 0x1_0000];
        let mut code = CodePages::new(mem.len());
        let mut ram = Ram { mem: &mut mem, code: &mut code, base: BASE };
        enable_queue(&mut v, 0);
        v.dev.push(&[(EV_KEY, 30, 1)]);
        v.process(&mut ram);
        assert!(!v.irq_line(), "no buffer offered yet");
        offer(&mut ram, 0, &[(DATA, 8, true)]);
        v.process(&mut ram);
        assert_eq!(ram.slice(DATA, 8).unwrap(), [1, 0, 30, 0, 1, 0, 0, 0]);
        assert_eq!(used(&mut ram, 0), (1, 8));
        assert!(v.irq_line());
    }

    #[test]
    fn config_space_describes_the_device() {
        let mut v = Virtio::new(Input::new(Kind::Tablet));
        v.write(0x100, 1, CFG_EV_BITS as u64);
        v.write(0x101, 1, EV_ABS as u64);
        assert_eq!(v.read(0x102, 1), 1, "one byte of bitmap");
        assert_eq!(v.read(0x108, 1), 0b11, "ABS_X and ABS_Y");
        v.write(0x100, 1, CFG_ABS_INFO as u64);
        v.write(0x101, 1, ABS_Y as u64);
        assert_eq!(v.read(0x10c, 4), ABS_MAX as u64);
        v.write(0x100, 1, 0x7f);
        assert_eq!(v.read(0x102, 1), 0, "unknown selector: empty");
    }
}
