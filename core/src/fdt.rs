//! Builds the flattened device tree that describes this machine to firmware
//! and to Linux. Same shape as QEMU virt's, so the same drivers bind.

use crate::bus::*;
use crate::devices::clint::TIMEBASE_HZ;
use crate::devices::framebuffer;
use crate::devices::plic::NUM_SOURCES;

/// Extensions the CPU implements, for `riscv,isa` and `riscv,isa-extensions`.
const SINGLE: &str = "imafdc";
const MULTI: [&str; 5] = ["zicntr", "zicsr", "zifencei", "sstc", "svadu"];

const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const END: u32 = 9;

#[derive(Default)]
struct Fdt {
    structure: Vec<u8>,
    strings: Vec<u8>,
}

impl Fdt {
    fn u32(&mut self, v: u32) {
        self.structure.extend(v.to_be_bytes());
    }

    fn align(&mut self) {
        self.structure.resize(self.structure.len().next_multiple_of(4), 0);
    }

    fn node(&mut self, name: &str, body: impl FnOnce(&mut Self)) {
        self.u32(BEGIN_NODE);
        self.structure.extend(name.bytes().chain([0]));
        self.align();
        body(self);
        self.u32(END_NODE);
    }

    fn prop(&mut self, name: &str, value: &[u8]) {
        let key: Vec<u8> = name.bytes().chain([0]).collect();
        let at = self.strings.windows(key.len()).position(|w| w == key).unwrap_or_else(|| {
            self.strings.extend(&key);
            self.strings.len() - key.len()
        });
        self.u32(PROP);
        self.u32(value.len() as u32);
        self.u32(at as u32);
        self.structure.extend(value);
        self.align();
    }

    fn cells(&mut self, name: &str, cells: &[u32]) {
        let bytes: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
        self.prop(name, &bytes);
    }

    /// One or more NUL-terminated strings.
    fn strs(&mut self, name: &str, values: &[&str]) {
        let bytes: Vec<u8> = values.iter().flat_map(|s| s.bytes().chain([0])).collect();
        self.prop(name, &bytes);
    }

    /// `reg` with 64-bit address and size.
    fn reg(&mut self, base: u64, size: u64) {
        self.cells("reg", &[(base >> 32) as u32, base as u32, (size >> 32) as u32, size as u32]);
    }

    fn finish(mut self) -> Vec<u8> {
        self.u32(END);
        const HEADER: usize = 40;
        const RESERVE_MAP: usize = 16; // just the terminating entry
        let structure_at = HEADER + RESERVE_MAP;
        let strings_at = structure_at + self.structure.len();
        let total = strings_at + self.strings.len();
        let header = [
            0xd00d_feed,
            total,
            structure_at,
            strings_at,
            HEADER,
            17, // version
            16, // last compatible version
            0,  // boot hart
            self.strings.len(),
            self.structure.len(),
        ];
        let mut out: Vec<u8> = header.iter().flat_map(|v| (*v as u32).to_be_bytes()).collect();
        out.extend([0; RESERVE_MAP]);
        out.extend(self.structure);
        out.extend(self.strings);
        out
    }
}

pub struct Config<'a> {
    pub dram_size: u64,
    pub cmdline: &'a str,
    /// `[start, end)` of the initial RAM disk.
    pub initrd: Option<(u64, u64)>,
}

pub fn build(config: &Config) -> Vec<u8> {
    const CPU_INTC: u32 = 1;
    const PLIC: u32 = 2;
    const TEST: u32 = 3;

    let mut t = Fdt::default();
    t.node("", |t| {
        t.cells("#address-cells", &[2]);
        t.cells("#size-cells", &[2]);
        t.strs("compatible", &["riscv-virtio"]);
        t.strs("model", &["riscv-emu,virt"]);

        t.node("chosen", |t| {
            t.cells("#address-cells", &[2]);
            t.cells("#size-cells", &[2]);
            t.prop("ranges", &[]);
            t.strs("bootargs", &[config.cmdline]);
            t.strs("stdout-path", &[&format!("/soc/serial@{UART_BASE:x}")]);
            if let Some((start, end)) = config.initrd {
                t.prop("linux,initrd-start", &start.to_be_bytes());
                t.prop("linux,initrd-end", &end.to_be_bytes());
            }
            t.node(&format!("framebuffer@{FB_BASE:x}"), |t| {
                t.strs("compatible", &["simple-framebuffer"]);
                t.reg(FB_BASE, framebuffer::SIZE as u64);
                t.cells("width", &[framebuffer::WIDTH as u32]);
                t.cells("height", &[framebuffer::HEIGHT as u32]);
                t.cells("stride", &[framebuffer::WIDTH as u32 * 4]);
                t.strs("format", &["x8r8g8b8"]);
            });
        });

        t.node(&format!("memory@{DRAM_BASE:x}"), |t| {
            t.strs("device_type", &["memory"]);
            t.reg(DRAM_BASE, config.dram_size);
        });

        t.node("cpus", |t| {
            t.cells("#address-cells", &[1]);
            t.cells("#size-cells", &[0]);
            t.cells("timebase-frequency", &[TIMEBASE_HZ as u32]);
            t.node("cpu@0", |t| {
                t.strs("device_type", &["cpu"]);
                t.cells("reg", &[0]);
                t.strs("status", &["okay"]);
                t.strs("compatible", &["riscv"]);
                t.strs("riscv,isa", &[&format!("rv64{SINGLE}_{}", MULTI.join("_"))]);
                t.strs("riscv,isa-base", &["rv64i"]);
                let single: Vec<String> = SINGLE.chars().map(String::from).collect();
                let all: Vec<&str> = single.iter().map(String::as_str).chain(MULTI).collect();
                t.strs("riscv,isa-extensions", &all);
                t.strs("mmu-type", &["riscv,sv39"]);
                t.node("interrupt-controller", |t| {
                    t.cells("#interrupt-cells", &[1]);
                    t.prop("interrupt-controller", &[]);
                    t.strs("compatible", &["riscv,cpu-intc"]);
                    t.cells("phandle", &[CPU_INTC]);
                });
            });
        });

        t.node("soc", |t| {
            t.cells("#address-cells", &[2]);
            t.cells("#size-cells", &[2]);
            t.strs("compatible", &["simple-bus"]);
            t.prop("ranges", &[]);

            t.node(&format!("clint@{CLINT_BASE:x}"), |t| {
                t.strs("compatible", &["sifive,clint0", "riscv,clint0"]);
                t.reg(CLINT_BASE, CLINT_SIZE);
                t.cells("interrupts-extended", &[CPU_INTC, 3, CPU_INTC, 7]); // MSI, MTI
            });
            t.node(&format!("plic@{PLIC_BASE:x}"), |t| {
                t.strs("compatible", &["sifive,plic-1.0.0", "riscv,plic0"]);
                t.reg(PLIC_BASE, PLIC_SIZE);
                t.cells("#address-cells", &[0]);
                t.cells("#interrupt-cells", &[1]);
                t.prop("interrupt-controller", &[]);
                t.cells("interrupts-extended", &[CPU_INTC, 11, CPU_INTC, 9]); // MEI, SEI
                t.cells("riscv,ndev", &[NUM_SOURCES as u32 - 1]);
                t.cells("phandle", &[PLIC]);
            });
            t.node(&format!("serial@{UART_BASE:x}"), |t| {
                t.strs("compatible", &["ns16550a"]);
                t.reg(UART_BASE, UART_SIZE);
                t.cells("clock-frequency", &[3_686_400]);
                t.cells("interrupts", &[UART_IRQ as u32]);
                t.cells("interrupt-parent", &[PLIC]);
            });
            for slot in 0..VIRTIO_SLOTS {
                let base = VIRTIO_BASE + slot * VIRTIO_SIZE;
                t.node(&format!("virtio_mmio@{base:x}"), |t| {
                    t.strs("compatible", &["virtio,mmio"]);
                    t.reg(base, VIRTIO_SIZE);
                    t.cells("interrupts", &[VIRTIO_IRQ as u32 + slot as u32]);
                    t.cells("interrupt-parent", &[PLIC]);
                });
            }
            t.node(&format!("test@{TEST_BASE:x}"), |t| {
                t.strs("compatible", &["sifive,test1", "sifive,test0", "syscon"]);
                t.reg(TEST_BASE, TEST_SIZE);
                t.cells("phandle", &[TEST]);
            });
        });

        for (name, value) in [("poweroff", 0x5555), ("reboot", 0x7777)] {
            t.node(name, |t| {
                t.strs("compatible", &[&format!("syscon-{name}")]);
                t.cells("regmap", &[TEST]);
                t.cells("offset", &[0]);
                t.cells("value", &[value]);
            });
        }
    });
    t.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_layout_are_consistent() {
        let dtb =
            build(&Config { dram_size: 128 << 20, cmdline: "console=ttyS0", initrd: Some((0x8400_0000, 0x8480_0000)) });
        let word = |i: usize| u32::from_be_bytes(dtb[4 * i..4 * i + 4].try_into().unwrap()) as usize;
        assert_eq!(word(0), 0xd00d_feed);
        assert_eq!(word(1), dtb.len());
        assert_eq!(word(3) + word(8), dtb.len(), "strings block ends the blob");
        assert_eq!(word(2) + word(9), word(3), "structure block is followed by strings");
        assert_eq!(word(2) % 4, 0);
        assert!(dtb.windows(13).any(|w| w == b"console=ttyS0"));
    }
}
