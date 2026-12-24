//! JavaScript bindings. Keep calls coarse: one `run()` executes many
//! instructions, so we never cross the JS/Wasm boundary per instruction.

use riscv_emu_core::devices::framebuffer;
use riscv_emu_core::{jit, BootConfig, ExitReason, Machine, Status};
use wasm_bindgen::prelude::*;

// Instantiating generated code has to happen in JS, against our own memory
// and function table. Table slots of removed functions are reused.
#[wasm_bindgen(inline_js = "
const free = [];
export function installRegion(bytes, memory, table) {
  try {
    const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), { e: { m: memory, t: table } });
    const slot = free.length ? free.pop() : table.grow(1);
    table.set(slot, instance.exports.f);
    return slot;
  } catch (err) {
    console.error('jit:', err);
    return 0;
  }
}
export function removeRegion(slot, table) {
  table.set(slot, null);
  free.push(slot);
}
")]
extern "C" {
    #[wasm_bindgen(js_name = installRegion)]
    fn install_region(bytes: &[u8], memory: &JsValue, table: &JsValue) -> usize;
    #[wasm_bindgen(js_name = removeRegion)]
    fn remove_region(slot: usize, table: &JsValue);
}

const JIT: jit::Host = jit::Host {
    install: |module| {
        let slot = install_region(module, &wasm_bindgen::memory(), &wasm_bindgen::function_table());
        (slot != 0).then_some(slot)
    },
    remove: |slot| remove_region(slot, &wasm_bindgen::function_table()),
};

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

    /// Boot `kernel` in S-mode through OpenSBI, with a device tree.
    pub fn boot(firmware: &[u8], kernel: &[u8], initrd: Option<Vec<u8>>, cmdline: &str, dram_mb: u32) -> Result<Emulator, JsError> {
        let mut m = Machine::new((dram_mb as usize) << 20);
        let config = BootConfig { firmware, kernel, initrd: initrd.as_deref(), cmdline };
        m.boot(&config).map_err(|e| JsError::new(&e))?;
        Ok(Emulator { m })
    }

    /// Translate hot guest code to WebAssembly from now on. `hot` overrides
    /// how often a jump target is reached before it is translated.
    pub fn enable_jit(&mut self, hot: Option<u16>) {
        self.m.enable_jit(JIT, hot.unwrap_or(jit::HOT));
    }

    /// A copy of guest RAM, for tests.
    pub fn ram(&self, addr: u64, len: usize) -> Vec<u8> {
        let at = (addr - riscv_emu_core::bus::DRAM_BASE) as usize;
        self.m.cpu.bus.dram[at..at + len].to_vec()
    }

    /// Regions translated so far, and instructions retired in them.
    pub fn jit_compiled(&self) -> f64 {
        self.m.jit().map_or(0.0, |j| j.compiled as f64)
    }
    pub fn jit_retired(&self) -> f64 {
        self.m.jit().map_or(0.0, |j| j.retired as f64)
    }

    /// The screen as RGBA, if it changed since the last call.
    pub fn take_frame(&mut self) -> Option<Vec<u8>> {
        let fb = &mut self.m.cpu.bus.fb;
        fb.take_dirty().then(|| fb.pixels.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect())
    }
    pub fn screen_width() -> usize {
        framebuffer::WIDTH
    }
    pub fn screen_height() -> usize {
        framebuffer::HEIGHT
    }

    /// `code` is a Linux evdev key code.
    pub fn key(&mut self, code: u16, down: bool) {
        self.m.key_event(code, down);
    }
    /// `x` and `y` run from 0 to 1 across the screen.
    pub fn pointer(&mut self, x: f64, y: f64, pressed: bool) {
        let scale = |v: f64| (v.clamp(0.0, 1.0) * 32767.0) as u32;
        self.m.pointer_event(scale(x), scale(y), pressed);
    }

    /// Exchange raw Ethernet frames with the host instead of the built-in gateway.
    pub fn use_host_network(&mut self) {
        self.m.use_host_network();
    }
    pub fn take_packet(&mut self) -> Option<Vec<u8>> {
        self.m.take_frame()
    }
    pub fn push_packet(&mut self, frame: Vec<u8>) {
        self.m.push_frame(frame);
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

    /// Instructions executed since power-on.
    pub fn executed(&self) -> f64 {
        self.m.executed as f64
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
        self.m.executed += 1;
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
