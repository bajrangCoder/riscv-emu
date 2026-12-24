// The JIT must be indistinguishable from the interpreter. Checks that by
//   1. running the official riscv-tests with everything translated at once
//   2. running random programs both ways and comparing all visible state
//
//   node web/test/jit.mjs [number of random programs] [seed]
import { readdirSync } from 'node:fs';
import { Emulator, ROOT, existsSync, read, run } from './emu.mjs';

let failures = 0;
const fail = (what) => (failures++, console.log(`FAIL ${what}`));

// ---- riscv-tests ---------------------------------------------------------------

const DIR = 'tests/riscv-tests/build/';
if (existsSync(ROOT + DIR)) {
  const names = readdirSync(ROOT + DIR).filter((n) => !n.includes('.'));
  let translated = 0;
  for (const name of names) {
    const emu = new Emulator(read(DIR + name), 16);
    emu.enable_jit(1);
    run(emu, { limit: 2e7 });
    if (emu.status() !== 1) fail(`${name}: ${emu.exit_message() || 'timeout'}`);
    translated += emu.jit_retired();
    emu.free();
  }
  console.log(`riscv-tests: ${names.length} run, ${translated} instructions in translated code`);
} else {
  console.log('riscv-tests not built (make riscv-tests), skipping');
}

// ---- random programs ---------------------------------------------------------------

let state = BigInt(process.argv[3] ?? 1);
const rnd = (n) => {
  state = (state * 6364136223846793005n + 1442695040888963407n) & 0xffff_ffff_ffff_ffffn;
  return Number((state >> 33n) % BigInt(n));
};
const pick = (list) => list[rnd(list.length)];

const R = (op, f3, f7, rd, a, b) => (f7 << 25) | (b << 20) | (a << 15) | (f3 << 12) | (rd << 7) | op;
const I = (op, f3, rd, a, imm) => ((imm & 0xfff) << 20) | (a << 15) | (f3 << 12) | (rd << 7) | op;
const S = (op, f3, a, b, imm) => (((imm >> 5) & 0x7f) << 25) | (b << 20) | (a << 15) | (f3 << 12) | ((imm & 31) << 7) | op;
const B = (f3, a, b, off) =>
  (((off >> 12) & 1) << 31) | (((off >> 5) & 63) << 25) | (b << 20) | (a << 15) | (f3 << 12) | (((off >> 1) & 15) << 8) | (((off >> 11) & 1) << 7) | 0x63;
const U = (op, rd, imm20) => (imm20 << 12) | (rd << 7) | op;

// x1 = loop counter, x2 = data area, x3 = scratch for the epilogue; others are random.
const reg = () => (rnd(8) === 0 ? 0 : 5 + rnd(27));
const freg = () => rnd(32);
const DATA = 0x8001_0000;

function randomInstruction() {
  const [rd, a, b] = [reg(), reg(), reg()];
  const imm = rnd(4096);
  switch (rnd(17)) {
    case 0: case 1: { // OP
      const f3 = rnd(8);
      return R(0x33, f3, (f3 === 0 || f3 === 5) && rnd(2) ? 0x20 : 0, rd, a, b);
    }
    case 2: { // OP-32
      const f3 = pick([0, 1, 5]);
      return R(0x3b, f3, f3 !== 1 && rnd(2) ? 0x20 : 0, rd, a, b);
    }
    case 3: return R(0x33, rnd(8), 1, rd, a, b); // M
    case 4: return R(0x3b, pick([0, 4, 5, 6, 7]), 1, rd, a, b);
    case 5: case 6: { // OP-IMM
      const f3 = rnd(8);
      if (f3 === 1) return I(0x13, 1, rd, a, rnd(64));
      if (f3 === 5) return I(0x13, 5, rd, a, rnd(64) | (rnd(2) << 10));
      return I(0x13, f3, rd, a, imm);
    }
    case 7: { // OP-IMM-32
      const f3 = pick([0, 1, 5]);
      return I(0x1b, f3, rd, a, f3 === 0 ? imm : rnd(32) | (f3 === 5 ? rnd(2) << 10 : 0));
    }
    case 8: return U(pick([0x37, 0x17]), rd, rnd(1 << 20));
    case 9: case 10: return I(0x03, rnd(7), rd, 2, rnd(2040)); // loads, any alignment
    case 11: case 12: return S(0x23, rnd(4), 2, b, rnd(2040));
    case 13: { // atomics on an aligned slot (address in x4)
      const f5 = pick([0, 1, 2, 3, 4, 8, 12, 16, 20, 24, 28]);
      return R(0x2f, 2 + rnd(2), f5 << 2, rd, 4, f5 === 2 ? 0 : b);
    }
    case 14: { // FP load/store and moves
      const f3 = 2 + rnd(2);
      return pick([I(0x07, f3, freg(), 2, rnd(255) * 8), S(0x27, f3, 2, freg(), rnd(255) * 8),
        R(0x53, 0, 0x79, freg(), a, 0), R(0x53, 0, 0x71, rd, freg(), 0), R(0x53, 7, 0x69, freg(), a, rnd(4))]);
    }
    case 15: { // FP arithmetic, singles and doubles, all rounding modes
      const d = rnd(4) ? 1 : 0;
      const rm = pick([0, 7, 7, 1, 2, 3, 4]);
      return pick([R(0x53, rm, d, freg(), freg(), freg()), R(0x53, rm, 4 | d, freg(), freg(), freg()),
        R(0x53, rm, 8 | d, freg(), freg(), freg()), R(0x53, rm, 12 | d, freg(), freg(), freg()),
        R(pick([0x43, 0x47, 0x4b, 0x4f]), rm, (freg() << 2) | d, freg(), freg(), freg()),
        R(0x53, rm, 0x2c | d, freg(), freg(), 0)]);
    }
    default: { // FP to integer registers
      const d = rnd(2);
      return pick([R(0x53, rnd(3), 0x50 | d, rd, freg(), freg()), R(0x53, 1, 0x70 | d, rd, freg(), 0),
        R(0x53, pick([0, 1, 7]), 0x60 | d, rd, freg(), rnd(4)), R(0x53, rnd(3), 0x10 | d, freg(), freg(), freg())]);
    }
  }
}

function randomProgram() {
  const p = [
    U(0x37, 3, 6), I(0x73, 2, 0, 3, 0x300), // mstatus.FS = dirty
    U(0x17, 2, 0x10), I(0x13, 0, 2, 2, -8), // x2 = DATA
    I(0x13, 0, 4, 2, 2040), // x4 = DATA + 2040
    I(0x13, 0, 1, 0, 40), // 40 iterations
  ];
  for (let r = 5; r < 32; r++) p.push(I(0x03, 3, r, 2, r * 8)); // random initial values
  for (let r = 0; r < 32; r++) p.push(I(0x07, 3, r, 2, 256 + r * 8));
  const top = p.length;
  const n = 20 + rnd(150);
  for (let i = 0; i < n; i++) {
    if (rnd(8) === 0 && i + 2 < n) {
      // a forward branch over up to 12 instructions
      const skip = 2 + rnd(Math.min(12, n - i - 1));
      p.push(B(pick([0, 1, 4, 5, 6, 7]), reg(), reg(), 4 * skip));
    } else {
      p.push(randomInstruction());
    }
  }
  p.push(I(0x13, 0, 1, 1, -1)); // x1--
  const back = (top - p.length) * 4;
  p.push(B(0, 1, 0, 8), 0x6f | (((back - 4) >> 20) & 1) << 31 | (((back - 4) >> 1) & 0x3ff) << 21 | (((back - 4) >> 11) & 1) << 20 | (((back - 4) >> 12) & 0xff) << 12);
  for (let r = 0; r < 32; r++) p.push(S(0x27, 3, 2, r, 1024 + r * 8)); // expose FP registers
  p.push(I(0x73, 2, 3, 0, 0x003)); // and fcsr
  p.push(U(0x37, 1, 0x100), U(0x37, 5, 5), I(0x13, 0, 5, 5, 0x555), S(0x23, 2, 1, 5, 0)); // power off

  const image = new Uint8Array(0x1_1000);
  const view = new DataView(image.buffer);
  p.forEach((inst, i) => view.setInt32(4 * i, inst, true));
  const special = [0n, 1n, -1n, 1n << 63n, (1n << 63n) - 1n, 0xffff_ffffn, 0x8000_0000n, 0x3ff0_0000_0000_0000n, 0x7ff0_0000_0000_0000n, 0x7ff8_0000_0000_0000n];
  for (let i = 0; i < 512; i++) {
    const value = rnd(3) ? (BigInt(rnd(2 ** 31)) << 33n) ^ BigInt(rnd(2 ** 31)) : pick(special);
    // Doubles of similar magnitude make arithmetic interesting.
    const v = i >= 32 && i < 64 && rnd(2) ? (0x3f0n + BigInt(rnd(32))) << 52n | (value & 0xf_ffff_ffff_ffffn) : value;
    view.setBigUint64(0x1_0000 + 8 * i, BigInt.asUintN(64, v), true);
  }
  return image;
}

const count = Number(process.argv[2] ?? 1500);
let retired = 0;
for (let i = 0; i < count; i++) {
  const seed = state;
  const image = randomProgram();
  const [plain, jit] = [false, true].map((on) => {
    const emu = new Emulator(image, 1);
    if (on) emu.enable_jit(1);
    run(emu, { limit: 1e6 });
    const s = {
      status: emu.status(), executed: emu.executed(), pc: emu.pc(),
      regs: Array.from(emu.regs()).join(), ram: Buffer.from(emu.ram(BigInt(DATA), 4096)).toString('hex'),
    };
    if (on) retired += emu.jit_retired();
    emu.free();
    return s;
  });
  if (plain.status !== 1) fail(`program ${i} (seed ${seed}) didn't finish: status ${plain.status}`);
  for (const k of Object.keys(plain)) {
    if (plain[k] !== jit[k]) {
      const at = typeof plain[k] === 'string' ? [...plain[k]].findIndex((c, j) => c !== jit[k][j]) : 0;
      fail(`program ${i} (seed ${seed}): ${k} differs at ${at}: ${String(plain[k]).slice(at, at + 40)} vs ${String(jit[k]).slice(at, at + 40)}`);
      break;
    }
  }
  if (failures > 5) break;
}
console.log(`random programs: ${count} run both ways, ${retired} instructions in translated code`);
console.log(failures ? `${failures} FAILED` : 'JIT matches the interpreter');
process.exit(failures ? 1 : 0);
