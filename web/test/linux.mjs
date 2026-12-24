// Boot Linux with the JIT on, use it, and power it off.
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { Emulator, read, run } from './emu.mjs';

const firmware = process.env.OPENSBI ?? '/opt/homebrew/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin';
const emu = Emulator.boot(new Uint8Array(readFileSync(firmware)), read('third_party/linux/Image'),
  read('third_party/linux/initramfs.cpio.gz'), 'quiet console=tty0 console=ttyS0', 256);
if (!process.argv.includes('--no-jit')) emu.enable_jit(process.env.HOT ? Number(process.env.HOT) : undefined);
const checks = {
  'uname -srm': /Linux \d\S+ riscv64/,
  'ip -4 addr show eth0': /inet 10\.0\.2\.15/,
  'ping -c 2 10.0.2.2': /2 packets received/,
  'wget -qO- http://10.0.2.2/': /Hello from the riscv-emu gateway/,
  'grep Name /proc/bus/input/devices': /riscv-emu keyboard[^]*riscv-emu tablet/,
  'ls /dev/fb0': /\/dev\/fb0/,
  "awk 'BEGIN { printf \"%.10f\\n\", 4*atan2(1,1) }'": /3\.1415926536/,
  'seq 1 300000 | md5sum': new RegExp(createHash('md5').update(Array.from({ length: 300000 }, (_, i) => `${i + 1}\n`).join('')).digest('hex')),
  'poweroff -f': /./,
};
const r = run(emu, { script: Object.keys(checks), prompt: '# \x1b[6n', limit: 1e10 });
let ok = emu.status() === 1;
for (const [command, expect] of Object.entries(checks)) {
  const pass = expect.test(r.output);
  ok &&= pass;
  console.log(`${pass ? 'ok  ' : 'FAIL'} ${command}`);
}
console.log(`${(emu.executed() / 1e9).toFixed(2)}G instructions in ${r.seconds.toFixed(1)}s (${r.mips.toFixed(0)} MIPS), ` +
  `${emu.jit_compiled()} regions, ${((100 * emu.jit_retired()) / emu.executed()).toFixed(1)}% translated; ${emu.exit_message() || 'still running'}`);
if (!ok || process.argv.includes('-v')) console.log(r.output.slice(-3500));
process.exit(ok ? 0 : 1);
