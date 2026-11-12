//! JavaScript bindings. Keep calls coarse: one `run()` executes many
//! instructions, so we never cross the JS/Wasm boundary per instruction.

use riscv_emu_core::{ExitReason, Machine, Status};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct Emulator {
    m: Machine,
}

#[wasm_bindgen]
impl Emulator {
    /// Create a machine with `dram_mb` MiB of RAM and load an ELF or raw image.
    #[wasm_bindgen(constructor)]
    pub fn new(image: &[u8], dram_mb: u32) -> Result<Emulator, JsError> {
        let mut m = Machine::new((dram_mb as usize) << 20);
        m.load_image(image).map_err(|e| JsError::new(&e))?;
        Ok(Emulator { m })
    }

    /// Attach a raw disk image as the virtio block device (before running).
    pub fn attach_disk(&mut self, image: Vec<u8>) {
        self.m.attach_disk(image);
    }

    /// Run up to `max_steps` instructions; returns how many ran.
    pub fn run(&mut self, max_steps: u32) -> u32 {
        self.m.run(max_steps as u64) as u32
    }

    /// 0 = running, 1 = pass, 2 = fail, 3 = fault, 4 = reset requested.
    pub fn status(&self) -> u32 {
        match &self.m.status {
            Status::Running => 0,
            Status::Exited(ExitReason::Pass) => 1,
            Status::Exited(ExitReason::Fail(_)) => 2,
            Status::Exited(ExitReason::Fault(_)) => 3,
            Status::Exited(ExitReason::Reset) => 4,
        }
    }

    pub fn exit_message(&self) -> String {
        match &self.m.status {
            Status::Running => String::new(),
            Status::Exited(ExitReason::Pass) => "guest powered off (PASS)".into(),
            Status::Exited(ExitReason::Fail(c)) => format!("guest exited with FAIL code {c}"),
            Status::Exited(ExitReason::Fault(msg)) => format!("FAULT: {msg}"),
            Status::Exited(ExitReason::Reset) => "guest requested reset".into(),
        }
    }

    /// True (once) if the last `run` stopped because the guest is waiting for input.
    pub fn idle(&mut self) -> bool {
        std::mem::take(&mut self.m.idle)
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        self.m.take_output()
    }

    pub fn push_input(&mut self, data: &[u8]) {
        self.m.push_input(data);
    }

    pub fn pc(&self) -> u64 {
        self.m.cpu.pc
    }

    pub fn instret(&self) -> f64 {
        self.m.cpu.csr.instret as f64
    }

    pub fn regs(&self) -> Vec<u64> {
        self.m.cpu.regs.to_vec()
    }

    /// Let real time pass while the guest is idle (10 MHz timer ticks).
    pub fn advance_time(&mut self, ticks: f64) {
        self.m.advance_time(ticks as u64);
    }

    /// Guest uptime according to the CLINT timer.
    pub fn uptime_ms(&self) -> f64 {
        (self.m.cpu.bus.clint.mtime / 10_000) as f64
    }

    /// Execute exactly one instruction (for the Step button).
    pub fn step(&mut self) {
        self.m.step();
    }

    /// Current privilege mode: 0 = U, 1 = S, 3 = M.
    pub fn mode(&self) -> u8 {
        self.m.cpu.mode
    }

    /// The raw instruction at pc, as hex (4 digits = compressed).
    pub fn next_inst(&mut self) -> String {
        self.m.cpu.peek_inst()
    }
}
