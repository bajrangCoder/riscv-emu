// Runs the emulator off the main thread so the UI never stalls.

import init, { Emulator } from './pkg/riscv_emu_wasm.js';
import type { ExitStatus, FromWorker, Stats, ToWorker } from './protocol';

const DRAM_MB = 128;
const BATCH = 100_000; // instructions per call into wasm
const SLICE_MS = 12; // run this long before yielding to the event loop
const STATS_MS = 250;

let emu: Emulator | null = null;
let running = false;
let scheduled = false;
let idle = false;

// Throughput accounting: only time spent actually executing counts.
let busyMs = 0;
let busyInstret = 0;
let mips = 0;
let uptimeMs = 0;
let lastStatsAt = 0;

const post = (msg: FromWorker, transfer: Transferable[] = []) =>
  (self as unknown as Worker).postMessage(msg, transfer);

// setTimeout(0) gets clamped to ~4ms when nested; a MessageChannel doesn't.
const channel = new MessageChannel();
channel.port1.onmessage = () => tick();

function schedule(wait: boolean) {
  if (scheduled || !running) return;
  scheduled = true;
  if (wait) setTimeout(tick, 10); // guest is waiting for a key: don't spin
  else channel.port2.postMessage(0);
}

const hex = (v: bigint) => '0x' + v.toString(16).padStart(16, '0');

function sendStats(force = false) {
  if (!emu) return;
  const now = performance.now();
  if (!force && now - lastStatsAt < STATS_MS) return;
  lastStatsAt = now;

  // Smooth the busy-time MIPS; decay toward 0 while idle or paused.
  const sample = busyMs > 1 ? busyInstret / busyMs / 1000 : 0;
  const busyFraction = Math.min(1, busyMs / STATS_MS);
  if (!running || idle) {
    mips = 0; // paused, halted or waiting for a key: nothing is executing
  } else {
    const target = sample * Math.max(busyFraction, 0.05);
    mips = mips === 0 ? target : mips * 0.5 + target * 0.5;
  }
  busyMs = 0;
  busyInstret = 0;

  const stats: Stats = {
    pc: hex(emu.pc()),
    next: emu.next_inst(),
    instret: emu.instret(),
    mips,
    idle: running && idle,
    mode: emu.mode(),
    uptimeMs,
    regs: Array.from(emu.regs(), hex),
  };
  post({ type: 'stats', stats });
}

function flushOutput() {
  if (!emu) return;
  const out = emu.take_output();
  if (out.length) post({ type: 'output', data: out }, [out.buffer]);
}

function finishIfExited(): boolean {
  if (!emu) return true;
  const status = emu.status() as ExitStatus;
  if (status === 0) return false;
  running = false;
  idle = false;
  sendStats(true);
  post({ type: 'exit', status, message: emu.exit_message() });
  return true;
}

/** When the guest went idle (WFI or polling an empty UART), for real-time catch-up. */
let idleSince: number | null = null;

function tick() {
  scheduled = false;
  if (!emu || !running) return;

  // While the guest slept, real time passed: let its 10 MHz timer catch up so
  // sleep() and timer interrupts happen on wall-clock time.
  if (idleSince !== null) {
    emu.advance_time((performance.now() - idleSince) * 10_000);
    idleSince = null;
  }

  idle = false;
  const start = performance.now();
  const before = emu.instret();
  try {
    while (performance.now() - start < SLICE_MS) {
      emu.run(BATCH);
      if (emu.status() !== 0) break;
      if (emu.idle()) {
        idle = true;
        idleSince = performance.now();
        break;
      }
    }
  } catch (err) {
    running = false;
    emu = null;
    post({ type: 'error', message: `emulator crashed: ${err}` });
    return;
  }
  const elapsed = performance.now() - start;
  uptimeMs += elapsed;
  if (!idle) {
    busyMs += elapsed;
    busyInstret += emu.instret() - before;
  }

  flushOutput();
  if (finishIfExited()) return;
  sendStats();
  schedule(idle);
}

const ready = init();

self.onmessage = async (e: MessageEvent<ToWorker>) => {
  const msg = e.data;
  switch (msg.type) {
    case 'boot':
      await ready;
      emu?.free();
      try {
        emu = new Emulator(new Uint8Array(msg.image), DRAM_MB);
        if (msg.disk) emu.attach_disk(new Uint8Array(msg.disk));
      } catch (err) {
        emu = null;
        running = false;
        post({ type: 'error', message: `cannot load image: ${err}` });
        return;
      }
      running = true;
      idle = false;
      mips = busyMs = busyInstret = uptimeMs = 0;
      idleSince = null;
      post({ type: 'ready' });
      sendStats(true);
      schedule(false);
      break;
    case 'input':
      if (emu) {
        emu.push_input(msg.data);
        idle = false;
        schedule(false);
      }
      break;
    case 'pause':
      running = false;
      idle = false;
      idleSince = null; // paused time doesn't count as guest time
      sendStats(true);
      break;
    case 'resume':
      if (emu && emu.status() === 0) {
        running = true;
        schedule(false);
      }
      break;
    case 'step':
      if (emu && !running && emu.status() === 0) {
        emu.step();
        flushOutput();
        if (!finishIfExited()) sendStats(true);
      }
      break;
  }
};
