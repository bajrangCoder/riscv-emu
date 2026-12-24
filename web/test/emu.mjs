// Loads the wasm build in Node, the way the browser worker does.
import { readFileSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { initSync, Emulator } from '../src/pkg/riscv_emu_wasm.js';

export const ROOT = fileURLToPath(new URL('../../', import.meta.url));
initSync({ module: readFileSync(new URL('../src/pkg/riscv_emu_wasm_bg.wasm', import.meta.url)) });
export { Emulator, existsSync };
export const read = (path) => new Uint8Array(readFileSync(ROOT + path));

/**
 * Run a guest, typing one line of `script` each time its output ends with
 * `prompt`. Stops when it exits, when `until` appears in the output, or
 * after `limit` instructions.
 */
export function run(emu, { script = [], prompt = '$ ', until, limit = 2e9 } = {}) {
  const lines = [...script];
  let output = '';
  const start = performance.now();
  while (emu.status() === 0 && emu.executed() < limit) {
    emu.run(1_000_000);
    const out = Buffer.from(emu.take_output()).toString('latin1');
    if (out) {
      output += out;
      if (until && output.includes(until)) break;
      if (output.endsWith(prompt) && lines.length) emu.push_input(Buffer.from(lines.shift() + '\n'));
    }
    if (emu.idle()) emu.advance_time(10_000); // nobody is waiting: skip ahead
  }
  const seconds = (performance.now() - start) / 1000;
  return { output, seconds, mips: emu.executed() / seconds / 1e6 };
}
