//! A RISC-V (RV64IMAC) emulator core.
//!
//! The memory map mirrors QEMU's `virt` machine, so the same guest binary
//! runs here and under `qemu-system-riscv64 -machine virt -bios none`:
//!
//! | Address       | Device                                  |
//! |---------------|-----------------------------------------|
//! | `0x0010_0000` | SiFive test finisher (power off / exit) |
//! | `0x1000_0000` | NS16550A UART                           |
//! | `0x8000_0000` | DRAM                                    |

pub mod bus;
pub mod cpu;
pub mod csr;
pub mod decode;
pub mod devices;
pub mod elf;
pub mod mmu;
pub mod trap;

use bus::Bus;
use cpu::Cpu;

/// Why the machine stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitReason {
    /// Guest wrote PASS (0x5555) to the test finisher.
    Pass,
    /// Guest wrote FAIL (0x3333) with an exit code.
    Fail(u32),
    /// Guest requested a reset (0x7777).
    Reset,
    /// The emulator hit a trap that the guest had no handler for.
    Fault(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running,
    Exited(ExitReason),
}

/// UART status reads with no pending input before we call the guest "idle".
const IDLE_POLLS: u32 = 2_000;

pub struct Machine {
    pub cpu: Cpu,
    pub status: Status,
    /// Set when `run` stopped early because the guest is busy-waiting on input.
    pub idle: bool,
}

impl Machine {
    pub fn new(dram_size: usize) -> Self {
        Machine {
            cpu: Cpu::new(Bus::new(dram_size)),
            status: Status::Running,
            idle: false,
        }
    }

    /// Load an ELF file, or a raw binary placed at the start of DRAM.
    pub fn load_image(&mut self, image: &[u8]) -> Result<(), String> {
        let entry = if elf::is_elf(image) {
            self.cpu.bus.tohost = elf::symbol(image, "tohost").unwrap_or(0);
            self.cpu.bus.fromhost = elf::symbol(image, "fromhost").unwrap_or(0);
            elf::load(image, &mut self.cpu.bus)?
        } else {
            self.cpu.bus.write_bytes(bus::DRAM_BASE, image)?;
            bus::DRAM_BASE
        };
        self.cpu.pc = entry;
        // Same boot convention as QEMU's reset vector: a0 = hart id, a1 = device tree.
        self.cpu.regs[10] = 0;
        self.cpu.regs[11] = 0;
        Ok(())
    }

    /// Execute a single instruction, handling traps.
    pub fn step(&mut self) {
        if self.status != Status::Running {
            return;
        }
        if let Err(e) = self.cpu.step() {
            if let Err(e) = self.cpu.take_trap(e) {
                let inst = self.cpu.peek_inst();
                self.status = Status::Exited(ExitReason::Fault(format!(
                    "unhandled {e} at pc={:#x} (inst={inst}); no trap handler installed (mtvec=0)",
                    self.cpu.pc
                )));
                return;
            }
        }
        // Hot path: a timer tick only needs the mtime >= mtimecmp comparison.
        // Exit requests and the full interrupt recompute (UART -> PLIC ->
        // MEIP/SEIP) are only looked at after a device register was touched.
        if self.cpu.bus.clint.tick() {
            let fired = self.cpu.bus.clint.timer_pending();
            self.cpu.csr.set_pending(csr::IRQ_MTI, fired);
            self.update_sstc();
        }
        if self.cpu.bus.attention {
            if let Some(value) = self.cpu.bus.htif_request.take() {
                self.serve_htif(value);
            }
            if let Some(reason) = self.cpu.bus.test.exit.take() {
                self.status = Status::Exited(reason);
            }
            self.update_interrupts();
        }
    }

    /// Serve a `tohost` request, then clear `tohost` (the guest spins until it's 0).
    fn serve_htif(&mut self, value: u64) {
        use devices::test_finisher::{decode_htif, HtifRequest};
        let bus = &mut self.cpu.bus;
        let mut reply = None;
        match decode_htif(value) {
            HtifRequest::Exit(0) => bus.test.exit = Some(ExitReason::Pass),
            HtifRequest::Exit(code) => bus.test.exit = Some(ExitReason::Fail(code)),
            HtifRequest::Putchar(c) => {
                bus.uart.host_write(&[c]);
                reply = Some(value & !0xffff_ffff_ffff); // ack: same device/command
            }
            HtifRequest::Syscall(magic) => {
                const SYS_WRITE: u64 = 64;
                let arg = |bus: &mut Bus, i: u64| bus.load(magic + 8 * i, 8).unwrap_or(0);
                if arg(bus, 0) == SYS_WRITE {
                    let (buf, len) = (arg(bus, 2), arg(bus, 3));
                    let bytes: Vec<u8> = (0..len).map(|i| bus.load(buf + i, 1).unwrap_or(0) as u8).collect();
                    bus.uart.host_write(&bytes);
                    let _ = bus.store(magic, 8, len); // return value
                }
                reply = Some(1);
            }
            HtifRequest::Unknown(_) => {}
        }
        let tohost = bus.tohost;
        let _ = bus.store(tohost, 8, 0);
        bus.htif_request = None; // the clearing store above isn't a request
        if let (Some(r), true) = (reply, bus.fromhost != 0) {
            let fromhost = bus.fromhost;
            let _ = bus.store(fromhost, 8, r);
        }
    }

    /// Sstc comparator: STIP = time >= stimecmp (only while menvcfg.STCE is set).
    #[inline(always)]
    fn update_sstc(&mut self) {
        if self.cpu.csr.sstc() {
            let fired = self.cpu.bus.clint.mtime >= self.cpu.csr.raw(csr::STIMECMP);
            self.cpu.csr.set_pending(csr::IRQ_STI, fired);
        }
    }

    /// Recompute the hardware-driven bits of `mip` from the devices.
    fn update_interrupts(&mut self) {
        let bus = &mut self.cpu.bus;
        bus.attention = false;
        let uart_line = bus.uart.irq_line();
        bus.plic.set_level(bus::UART_IRQ, uart_line);
        let virtio_line = bus.virtio.irq_line();
        bus.plic.set_level(bus::VIRTIO_IRQ, virtio_line);
        let csr = &mut self.cpu.csr;
        csr.set_pending(csr::IRQ_MTI, bus.clint.timer_pending());
        csr.set_pending(csr::IRQ_MSI, bus.clint.msip & 1 != 0);
        csr.set_pending(csr::IRQ_MEI, bus.plic.interrupt(0));
        csr.set_pending(csr::IRQ_SEI, bus.plic.interrupt(1));
        self.update_sstc();
    }

    /// Run up to `max_steps` instructions. Returns how many ran.
    ///
    /// Stops early when the machine exits, or sets `idle` and stops when the
    /// guest is sleeping in WFI or spinning on an empty UART. The host should
    /// then wait (for input or real time to pass) and call `advance_time`.
    pub fn run(&mut self, max_steps: u64) -> u64 {
        let mut n = 0;
        while n < max_steps && self.status == Status::Running {
            self.step();
            n += 1;
            if self.cpu.wfi {
                self.idle = true;
                break;
            }
            if self.cpu.bus.uart.empty_polls >= IDLE_POLLS {
                self.cpu.bus.uart.empty_polls = 0;
                self.idle = true;
                break;
            }
        }
        n
    }

    /// Let `ticks` of 10 MHz timer time pass (used while the guest is idle).
    pub fn advance_time(&mut self, ticks: u64) {
        let clint = &mut self.cpu.bus.clint;
        clint.mtime = clint.mtime.wrapping_add(ticks);
        self.update_interrupts();
    }

    /// Timer ticks until the next armed and enabled timer fires: the CLINT
    /// machine timer or the Sstc supervisor timer (`stimecmp`).
    pub fn ticks_until_timer(&self) -> Option<u64> {
        let csr = &self.cpu.csr;
        let mtime = self.cpu.bus.clint.mtime;
        let mie = csr.raw(csr::MIE);
        let mut deadlines = [None, None];
        if mie >> csr::IRQ_MTI & 1 == 1 && self.cpu.bus.clint.mtimecmp != u64::MAX {
            deadlines[0] = Some(self.cpu.bus.clint.mtimecmp);
        }
        if csr.sstc() && mie >> csr::IRQ_STI & 1 == 1 && csr.raw(csr::STIMECMP) != u64::MAX {
            deadlines[1] = Some(csr.raw(csr::STIMECMP));
        }
        deadlines.into_iter().flatten().min().map(|d| d.saturating_sub(mtime))
    }

    /// Attach a raw disk image as the virtio block device.
    pub fn attach_disk(&mut self, image: Vec<u8>) {
        self.cpu.bus.virtio.attach(image);
    }

    pub fn disk_image(&self) -> &[u8] {
        self.cpu.bus.virtio.image()
    }

    pub fn has_pending_input(&self) -> bool {
        self.cpu.bus.uart.has_input()
    }

    pub fn push_input(&mut self, bytes: &[u8]) {
        self.cpu.bus.uart.push_input(bytes);
        self.cpu.bus.attention = true;
        self.update_interrupts();
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        self.cpu.bus.uart.take_output()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::{CLINT_BASE, DRAM_BASE, PLIC_BASE, UART_BASE};

    fn mip(m: &Machine) -> u64 {
        m.cpu.csr.raw(csr::MIP)
    }

    #[test]
    fn timer_raises_mtip_when_mtime_reaches_mtimecmp() {
        let mut m = Machine::new(1 << 16);
        m.cpu.bus.store(CLINT_BASE + 0x4000, 8, 100).unwrap(); // mtimecmp = 100
        m.advance_time(99);
        assert_eq!(mip(&m) >> csr::IRQ_MTI & 1, 0);
        m.advance_time(1);
        assert_eq!(mip(&m) >> csr::IRQ_MTI & 1, 1);
        // Re-arming the timer lowers the line again.
        m.cpu.bus.store(CLINT_BASE + 0x4000, 8, 1000).unwrap();
        m.advance_time(0);
        assert_eq!(mip(&m) >> csr::IRQ_MTI & 1, 0);
    }

    #[test]
    fn uart_rx_reaches_meip_through_the_plic() {
        let mut m = Machine::new(1 << 16);
        let bus = &mut m.cpu.bus;
        bus.store(UART_BASE + 1, 1, 1).unwrap(); // IER: RX interrupt
        bus.store(PLIC_BASE + 4 * bus::UART_IRQ as u64, 4, 1).unwrap(); // priority
        bus.store(PLIC_BASE + 0x2000, 4, 1 << bus::UART_IRQ).unwrap(); // enable, context 0
        m.push_input(b"hi");
        assert_eq!(mip(&m) >> csr::IRQ_MEI & 1, 1);

        let claim = PLIC_BASE + 0x20_0004;
        assert_eq!(m.cpu.bus.load(claim, 4).unwrap(), bus::UART_IRQ as u64);
        m.advance_time(0);
        assert_eq!(mip(&m) >> csr::IRQ_MEI & 1, 0, "in service");
        m.cpu.bus.load(UART_BASE, 1).unwrap(); // read 'h', 'i' still waiting
        m.cpu.bus.store(claim, 4, bus::UART_IRQ as u64).unwrap(); // complete
        m.advance_time(0);
        assert_eq!(mip(&m) >> csr::IRQ_MEI & 1, 1, "more data, so it fires again");
    }

    #[test]
    fn sstc_drives_stip_from_stimecmp() {
        let mut m = Machine::new(1 << 16);
        let stip = |m: &Machine| m.cpu.csr.raw(csr::MIP) >> csr::IRQ_STI & 1;
        m.cpu.csr.write(csr::STIMECMP, 500);
        m.advance_time(1_000);
        assert_eq!(stip(&m), 0, "comparator ignored until menvcfg.STCE");

        m.cpu.csr.write(csr::MENVCFG, csr::MENVCFG_STCE);
        m.advance_time(0);
        assert_eq!(stip(&m), 1, "time 1000 >= stimecmp 500");
        m.cpu.csr.write(csr::MIP, 0);
        assert_eq!(stip(&m), 1, "STIP is read-only under Sstc");

        m.cpu.csr.write(csr::STIMECMP, 5_000); // the handler re-arms the timer
        m.advance_time(0);
        assert_eq!(stip(&m), 0);
    }

    #[test]
    fn transmit_polling_is_not_idle() {
        // Like xv6's uartputc_sync: poll LSR, write THR, for a long message.
        let mut m = Machine::new(1 << 16);
        for i in 0..10_000 {
            m.cpu.bus.load(UART_BASE + 5, 1).unwrap();
            m.cpu.bus.store(UART_BASE, 1, b'a' as u64 + i % 26).unwrap();
        }
        assert_eq!(m.cpu.bus.uart.empty_polls, 0);
    }

    #[test]
    fn ticks_until_timer_sees_sstc() {
        let mut m = Machine::new(1 << 16);
        assert_eq!(m.ticks_until_timer(), None);
        m.cpu.csr.write(csr::MENVCFG, csr::MENVCFG_STCE);
        m.cpu.csr.write(csr::MIE, 1 << csr::IRQ_STI);
        m.cpu.csr.write(csr::STIMECMP, 700);
        m.advance_time(200);
        assert_eq!(m.ticks_until_timer(), Some(500));
    }

    #[test]
    fn wfi_sleeps_until_the_timer_fires() {
        let mut m = Machine::new(1 << 16);
        m.cpu.bus.store(DRAM_BASE, 4, 0x1050_0073).unwrap(); // wfi
        m.cpu.bus.store(DRAM_BASE + 4, 4, 0x0010_0513).unwrap(); // li a0, 1
        m.cpu.csr.write(csr::MIE, 1 << csr::IRQ_MTI); // enabled locally, MIE global off
        m.cpu.bus.store(CLINT_BASE + 0x4000, 8, 1_000).unwrap();

        m.run(100);
        assert!(m.idle && m.cpu.wfi, "stalled in WFI");
        assert_eq!(m.ticks_until_timer(), Some(1_000 - m.cpu.bus.clint.mtime));
        m.idle = false;
        m.run(100);
        assert_eq!(m.cpu.regs[10], 0, "still asleep: no time passed");

        m.idle = false;
        m.advance_time(m.ticks_until_timer().unwrap());
        m.run(1);
        assert!(!m.cpu.wfi);
        assert_eq!(m.cpu.regs[10], 1, "woke and continued after WFI");
    }
}
