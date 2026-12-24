// Interpreter vs JIT speed on real guests, in Node's wasm engine (V8).
import { Emulator, ROOT, existsSync, read, run } from './emu.mjs';

const GUESTS = {
  // `long` replaces `script` for the JIT, which finishes the short one too fast to time.
  hello: { image: 'guest/hello/target/riscv64gc-unknown-none-elf/release/hello', prompt: 'rv64\x1b[0m> ', script: ['primes 300000', 'poweroff'], long: ['primes 5000000', 'poweroff'] },
  xv6: { image: 'third_party/xv6-riscv/kernel/kernel', disk: 'third_party/xv6-riscv/fs.img', script: ['cat README | wc', 'echo fin | cat'], until: '\nfin' },
};
for (const [name, g] of Object.entries(GUESTS)) {
  if (!existsSync(ROOT + g.image)) continue;
  const row = [];
  for (const jit of [false, true]) {
    const emu = new Emulator(read(g.image), 128);
    if (g.disk) emu.attach_disk(read(g.disk));
    if (jit) emu.enable_jit();
    const r = run(emu, { ...g, script: (jit && g.long) || g.script, limit: 1e10 });
    row.push(`${jit ? 'jit' : 'interpreter'} ${r.mips.toFixed(0)} MIPS (${r.seconds.toFixed(1)}s)`);
    if (jit) row.push(`${emu.jit_compiled()} regions, ${((100 * emu.jit_retired()) / emu.executed()).toFixed(1)}% translated`);
    if (process.argv.includes('-v')) console.log(r.output.slice(-400));
    emu.free();
  }
  console.log(`${name.padEnd(6)} ${row.join(' | ')}`);
}
