//! Platform-Level Interrupt Controller (as on QEMU virt), for one hart with two
//! contexts: 0 = M-mode (drives MEIP), 1 = S-mode (drives SEIP).
//!
//! Sources are level-triggered: while a device holds its line high the source
//! stays pending, except between claim and complete.

pub const NUM_SOURCES: usize = 64;
pub const NUM_CONTEXTS: usize = 2;

const PRIORITY: u64 = 0x0000;
const PENDING: u64 = 0x1000;
const ENABLE: u64 = 0x2000;
const ENABLE_STRIDE: u64 = 0x80;
const CONTEXT: u64 = 0x20_0000;
const CONTEXT_STRIDE: u64 = 0x1000;

pub struct Plic {
    priority: [u32; NUM_SOURCES],
    pending: u64,
    enable: [u64; NUM_CONTEXTS],
    threshold: [u32; NUM_CONTEXTS],
    /// Claimed but not yet completed.
    in_service: u64,
}

impl Default for Plic {
    fn default() -> Self {
        Plic {
            priority: [0; NUM_SOURCES],
            pending: 0,
            enable: [0; NUM_CONTEXTS],
            threshold: [0; NUM_CONTEXTS],
            in_service: 0,
        }
    }
}

impl Plic {
    /// A device drives its interrupt line.
    pub fn set_level(&mut self, source: usize, high: bool) {
        let bit = 1u64 << source;
        if high && self.in_service & bit == 0 {
            self.pending |= bit;
        } else if !high {
            self.pending &= !bit;
        }
    }

    /// Highest-priority source that context `ctx` would get from a claim.
    fn best(&self, ctx: usize) -> Option<usize> {
        let candidates = self.pending & self.enable[ctx] & !self.in_service;
        if candidates == 0 {
            return None;
        }
        let mut best: Option<usize> = None;
        for src in 1..NUM_SOURCES {
            if candidates >> src & 1 == 0 || self.priority[src] <= self.threshold[ctx] {
                continue;
            }
            if best.is_none_or(|b| self.priority[src] > self.priority[b]) {
                best = Some(src);
            }
        }
        best
    }

    /// Whether context `ctx`'s external interrupt line (MEIP/SEIP) is asserted.
    pub fn interrupt(&self, ctx: usize) -> bool {
        self.best(ctx).is_some()
    }

    fn claim(&mut self, ctx: usize) -> u32 {
        match self.best(ctx) {
            Some(src) => {
                self.pending &= !(1 << src);
                self.in_service |= 1 << src;
                src as u32
            }
            None => 0,
        }
    }

    fn complete(&mut self, src: u32) {
        if (src as usize) < NUM_SOURCES {
            self.in_service &= !(1 << src);
        }
    }

    /// Decode a context-region offset into (context, register offset within it).
    fn context(offset: u64) -> Option<(usize, u64)> {
        let ctx = ((offset - CONTEXT) / CONTEXT_STRIDE) as usize;
        (ctx < NUM_CONTEXTS).then(|| (ctx, (offset - CONTEXT) % CONTEXT_STRIDE))
    }

    pub fn read(&mut self, offset: u64) -> u32 {
        match offset {
            PRIORITY..=0xfff => self.priority.get((offset / 4) as usize).copied().unwrap_or(0),
            PENDING..=0x1fff => match (offset - PENDING) / 4 {
                w @ 0..=1 => (self.pending >> (32 * w)) as u32,
                _ => 0,
            },
            ENABLE..=0x1f_ffff => {
                let ctx = ((offset - ENABLE) / ENABLE_STRIDE) as usize;
                let word = (offset - ENABLE) % ENABLE_STRIDE / 4;
                match (ctx < NUM_CONTEXTS, word) {
                    (true, w @ 0..=1) => (self.enable[ctx] >> (32 * w)) as u32,
                    _ => 0,
                }
            }
            _ if offset >= CONTEXT => match Self::context(offset) {
                Some((ctx, 0)) => self.threshold[ctx],
                Some((ctx, 4)) => self.claim(ctx),
                _ => 0,
            },
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u64, value: u32) {
        match offset {
            PRIORITY..=0xfff => {
                if let Some(p) = self.priority.get_mut((offset / 4) as usize) {
                    *p = value & 7;
                }
            }
            ENABLE..=0x1f_ffff => {
                let ctx = ((offset - ENABLE) / ENABLE_STRIDE) as usize;
                let word = (offset - ENABLE) % ENABLE_STRIDE / 4;
                if ctx < NUM_CONTEXTS && word <= 1 {
                    let shift = 32 * word;
                    let e = &mut self.enable[ctx];
                    // Source 0 doesn't exist.
                    *e = ((*e & !(0xffff_ffff << shift)) | (value as u64) << shift) & !1;
                }
            }
            _ if offset >= CONTEXT => match Self::context(offset) {
                Some((ctx, 0)) => self.threshold[ctx] = value & 7,
                Some((_, 4)) => self.complete(value),
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_complete_cycle() {
        let mut p = Plic::default();
        p.write(10 * 4, 1); // priority[10] = 1
        p.write(ENABLE, 1 << 10); // context 0 enables source 10
        p.set_level(10, true);
        assert!(p.interrupt(0));
        assert!(!p.interrupt(1), "context 1 didn't enable it");

        assert_eq!(p.read(CONTEXT + 4), 10); // claim
        assert!(!p.interrupt(0), "in service until completed");
        p.set_level(10, true); // device still asserting
        assert!(!p.interrupt(0));

        p.write(CONTEXT + 4, 10); // complete
        p.set_level(10, true);
        assert!(p.interrupt(0), "level still high, so pending again");
        p.set_level(10, false);
        assert!(!p.interrupt(0));
    }

    #[test]
    fn threshold_masks() {
        let mut p = Plic::default();
        p.write(10 * 4, 2);
        p.write(ENABLE, 1 << 10);
        p.write(CONTEXT, 2); // threshold 2: priority must be > 2
        p.set_level(10, true);
        assert!(!p.interrupt(0));
        p.write(CONTEXT, 1);
        assert!(p.interrupt(0));
    }
}
