// Messages between the UI thread and the emulator worker.

export type ToWorker =
  | { type: 'boot'; image: ArrayBuffer; disk?: ArrayBuffer }
  | { type: 'input'; data: Uint8Array }
  | { type: 'pause' }
  | { type: 'resume' }
  | { type: 'step' };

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
}

/** 0 running, 1 pass, 2 fail, 3 fault, 4 reset (mirrors Emulator::status). */
export type ExitStatus = 0 | 1 | 2 | 3 | 4;

export type FromWorker =
  | { type: 'ready' }
  | { type: 'output'; data: Uint8Array }
  | { type: 'stats'; stats: Stats }
  | { type: 'exit'; status: ExitStatus; message: string }
  | { type: 'error'; message: string };
