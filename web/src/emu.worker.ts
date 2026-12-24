// Runs the emulator off the main thread so the UI never stalls.

import init, { Emulator } from './pkg/riscv_emu_wasm.js';
import type { ExitStatus, FromWorker, MachineConfig, Stats, ToWorker } from './protocol';

const BATCH = 100_000; // instructions per call into wasm
const SLICE_MS = 12; // run this long before yielding to the event loop
const STATS_MS = 250;
const FRAME_MS = 33;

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
    instret: emu.executed(),
    mips,
    idle: running && idle,
    mode: emu.mode(),
    uptimeMs,
    regs: Array.from(emu.regs(), hex),
    regions: emu.jit_compiled(),
  };
  post({ type: 'stats', stats });
}

function flushOutput() {
  if (!emu) return;
  const out = emu.take_output();
  if (out.length) post({ type: 'output', data: out }, [out.buffer]);
}

let lastFrameAt = 0;

function sendFrame() {
  const now = performance.now();
  if (!emu || now - lastFrameAt < FRAME_MS) return;
  const pixels = emu.take_frame();
  if (!pixels) return;
  lastFrameAt = now;
  post({ type: 'frame', width: Emulator.screen_width(), height: Emulator.screen_height(), pixels }, [pixels.buffer]);
}

// ---- optional network relay ---------------------------------------------------

let relay: WebSocket | null = null;

function connectRelay(url: string) {
  const socket = new WebSocket(url);
  socket.binaryType = 'arraybuffer';
  socket.onmessage = (e) => {
    if (relay !== socket || !(e.data instanceof ArrayBuffer)) return;
    emu?.push_packet(new Uint8Array(e.data));
    wake();
  };
  socket.onerror = () => post({ type: 'output', data: new TextEncoder().encode(`\r\n[network relay ${url} unreachable]\r\n`) });
  relay = socket;
}

function sendPackets() {
  if (!emu || !relay) return;
  for (let p = emu.take_packet(); p; p = emu.take_packet()) {
    if (relay.readyState === WebSocket.OPEN) relay.send(p as Uint8Array<ArrayBuffer>);
  }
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
  const before = emu.executed();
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
    busyInstret += emu.executed() - before;
  }

  flushOutput();
  sendFrame();
  sendPackets();
  if (finishIfExited()) return;
  sendStats();
  schedule(idle);
}

/** The host gave a sleeping guest something to do. */
function wake() {
  idle = false;
  schedule(false);
}

function build(c: MachineConfig): Emulator {
  const bytes = (b: ArrayBuffer) => new Uint8Array(b);
  const memory = c.memoryMB ?? 128;
  const e = c.firmware
    ? Emulator.boot(bytes(c.firmware), bytes(c.image), c.initrd && bytes(c.initrd), c.cmdline ?? '', memory)
    : new Emulator(bytes(c.image), memory);
  if (c.disk) e.attach_disk(bytes(c.disk));
  if (c.jit) e.enable_jit();
  return e;
}

const ready = init();

self.onmessage = async (e: MessageEvent<ToWorker>) => {
  const msg = e.data;
  switch (msg.type) {
    case 'boot':
      await ready;
      emu?.free();
      emu = null;
      relay?.close();
      relay = null;
      try {
        emu = build(msg.machine);
        if (msg.machine.network) {
          emu.use_host_network();
          connectRelay(msg.machine.network);
        }
      } catch (err) {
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
        wake();
      }
      break;
    case 'key':
      emu?.key(msg.code, msg.down);
      wake();
      break;
    case 'pointer':
      emu?.pointer(msg.x, msg.y, msg.pressed);
      wake();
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
