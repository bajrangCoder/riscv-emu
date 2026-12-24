// xv6's own torture suite with the JIT on.
import { Emulator, read, run } from './emu.mjs';

const emu = new Emulator(read('third_party/xv6-riscv/kernel/kernel'), 128);
emu.attach_disk(read('third_party/xv6-riscv/fs.img'));
emu.enable_jit();
const r = run(emu, { script: ['usertests -q'], until: 'TESTS', limit: 6e10 });
const passed = (r.output.match(/OK\r?\n/g) ?? []).length;
const ok = r.output.includes('ALL TESTS PASSED');
console.log(`usertests: ${passed} OK, ${ok ? 'ALL TESTS PASSED' : 'FAILED'}`);
console.log(`${(emu.executed() / 1e9).toFixed(1)}G instructions in ${r.seconds.toFixed(0)}s (${r.mips.toFixed(0)} MIPS), ${emu.jit_compiled()} regions`);
if (!ok) console.log(r.output.slice(-1500));
process.exit(ok ? 0 : 1);
