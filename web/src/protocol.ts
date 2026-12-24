// Messages between the UI thread and the emulator worker.

export type ToWorker =
  | { type: 'boot'; machine: MachineConfig }
  | { type: 'input'; data: Uint8Array }
  | { type: 'pause' }
  | { type: 'resume' }
  | { type: 'step' }
  /** A Linux evdev key code going down or up. */
  | { type: 'key'; code: number; down: boolean }
  /** Pointer position as a fraction of the screen. */
  | { type: 'pointer'; x: number; y: number; pressed: boolean };

export interface MachineConfig {
  /** ELF, raw binary, or (with firmware) a Linux Image. */
  image: ArrayBuffer;
  /** Virtio disk image. */
  disk?: ArrayBuffer;
  /** OpenSBI: the image then boots in S-mode with a device tree. */
  firmware?: ArrayBuffer;
  initrd?: ArrayBuffer;
  cmdline?: string;
  memoryMB?: number;
  jit: boolean;
  /** WebSocket relay carrying raw Ethernet frames, instead of the built-in gateway. */
  network?: string;
}

export interface Stats {
  pc: string;
  /** Raw instruction at pc (4 hex digits = compressed). */
  next: string;
  instret: number;
  /** Smoothed millions of instructions per second; 0 while idle or paused. */
  mips: number;
  /** Guest is spinning on an empty UART, waiting for a key. */
  idle: boolean;
  /** 0 = U, 1 = S, 3 = M */
  mode: number;
  /** Wall-clock milliseconds spent running. */
  uptimeMs: number;
  regs: string[];
  /** Regions of guest code translated to WebAssembly. */
  regions: number;
}

/** 0 running, 1 pass, 2 fail, 3 fault, 4 reset (mirrors Emulator::status). */
export type ExitStatus = 0 | 1 | 2 | 3 | 4;

export type FromWorker =
  | { type: 'ready' }
  | { type: 'output'; data: Uint8Array }
  | { type: 'stats'; stats: Stats }
  /** The framebuffer, as RGBA. */
  | { type: 'frame'; width: number; height: number; pixels: Uint8Array }
  | { type: 'exit'; status: ExitStatus; message: string }
  | { type: 'error'; message: string };
