import { open, type Theme } from 'rioterm';
import type { FromWorker, Stats, ToWorker } from './protocol';
import './style.css';

const ABI = [
  'zero', 'ra', 'sp', 'gp', 'tp', 't0', 't1', 't2', 's0', 's1', 'a0', 'a1', 'a2', 'a3', 'a4', 'a5',
  'a6', 'a7', 's2', 's3', 's4', 's5', 's6', 's7', 's8', 's9', 's10', 's11', 't3', 't4', 't5', 't6',
];
const MODES: Record<number, string> = { 0: 'User', 1: 'Supervisor', 3: 'Machine' };

const theme: Theme = {
  foreground: '#d6dde6',
  background: '#0a0d12',
  cursor: '#7ee787',
  selectionForeground: '#0a0d12',
  selectionBackground: '#79c0ff',
  black: '#1a1f27',
  red: '#ff7b72',
  green: '#7ee787',
  yellow: '#e3b341',
  blue: '#79c0ff',
  magenta: '#d2a8ff',
  cyan: '#56d4dd',
  white: '#c9d1d9',
  brightBlack: '#6e7681',
  brightRed: '#ffa198',
  brightGreen: '#56d364',
  brightYellow: '#f2cc60',
  brightBlue: '#a5d6ff',
  brightMagenta: '#e2c5ff',
  brightCyan: '#87e8ee',
  brightWhite: '#f0f6fc',
};

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const ui = {
  status: $('status'),
  mips: $('mips'),
  spark: $<HTMLCanvasElement>('spark'),
  pc: $('pc'),
  next: $('next'),
  instret: $('instret'),
  mode: $('mode'),
  regs: $('regs'),
  run: $<HTMLButtonElement>('btn-run'),
  step: $<HTMLButtonElement>('btn-step'),
  reset: $<HTMLButtonElement>('btn-reset'),
  file: $<HTMLInputElement>('file'),
  guest: $<HTMLSelectElement>('guest'),
};

// ---- machine state ----------------------------------------------------------

type State = 'booting' | 'running' | 'waiting' | 'paused' | 'halted' | 'fault';
const LABELS: Record<State, string> = {
  booting: 'Booting',
  running: 'Running',
  waiting: 'Waiting for input',
  paused: 'Paused',
  halted: 'Halted',
  fault: 'Fault',
};
let state: State = 'booting';

function setState(next: State) {
  if (next === state && ui.status.dataset.state === next) return;
  state = next;
  ui.status.textContent = LABELS[next];
  ui.status.dataset.state = next;
  const live = next === 'running' || next === 'waiting';
  ui.run.textContent = live ? 'Pause' : 'Run';
  ui.run.disabled = !(live || next === 'paused');
  ui.step.disabled = next !== 'paused';
  ui.reset.disabled = next === 'booting';
}

// ---- registers --------------------------------------------------------------

const regCells = ABI.map((name, i) => {
  const row = document.createElement('div');
  row.className = 'reg';
  row.innerHTML = `<span class="reg-name">${name}<sub>x${i}</sub></span><span class="reg-val"></span>`;
  ui.regs.appendChild(row);
  return row.querySelector('.reg-val') as HTMLElement;
});
let prevRegs: string[] = [];

function renderHex(el: HTMLElement, v: string) {
  // Dim the leading zeros so the significant digits stand out.
  const digits = v.slice(2);
  const lead = Math.min(digits.match(/^0*/)![0].length, 15);
  el.innerHTML = `<i>0x${digits.slice(0, lead)}</i>${digits.slice(lead)}`;
}

function flash(el: HTMLElement) {
  el.classList.remove('flash');
  void el.offsetWidth; // restart the animation
  el.classList.add('flash');
}

// ---- speed sparkline ----------------------------------------------------------

const history: number[] = new Array(60).fill(0);

function drawSpark() {
  const c = ui.spark;
  const dpr = devicePixelRatio || 1;
  const w = c.clientWidth;
  const h = c.clientHeight;
  if (c.width !== w * dpr) {
    c.width = w * dpr;
    c.height = h * dpr;
  }
  const ctx = c.getContext('2d')!;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  const max = Math.max(50, ...history) * 1.1;
  const step = w / (history.length - 1);
  const y = (v: number) => h - 1 - (v / max) * (h - 3);

  ctx.beginPath();
  history.forEach((v, i) => (i ? ctx.lineTo(i * step, y(v)) : ctx.moveTo(0, y(v))));
  ctx.lineTo(w, h);
  ctx.lineTo(0, h);
  ctx.closePath();
  const grad = ctx.createLinearGradient(0, 0, 0, h);
  grad.addColorStop(0, 'rgba(126, 231, 135, 0.28)');
  grad.addColorStop(1, 'rgba(126, 231, 135, 0)');
  ctx.fillStyle = grad;
  ctx.fill();

  ctx.beginPath();
  history.forEach((v, i) => (i ? ctx.lineTo(i * step, y(v)) : ctx.moveTo(0, y(v))));
  ctx.strokeStyle = '#7ee787';
  ctx.lineWidth = 1.5;
  ctx.stroke();
}

// ---- stats ------------------------------------------------------------------

function showStats(s: Stats) {
  renderHex(ui.pc, s.pc);
  ui.next.textContent = s.next.length === 4 ? `${s.next}  (compressed)` : s.next;
  ui.instret.textContent = s.instret.toLocaleString('en-US');
  ui.mode.textContent = MODES[s.mode] ?? String(s.mode);
  ui.mips.textContent = s.mips >= 10 ? s.mips.toFixed(0) : s.mips.toFixed(1);

  history.push(s.mips);
  history.shift();
  drawSpark();

  s.regs.forEach((v, i) => {
    if (prevRegs[i] === v) return;
    renderHex(regCells[i], v);
    if (prevRegs.length) flash(regCells[i]);
  });
  prevRegs = s.regs;

  if (state === 'running' || state === 'waiting') setState(s.idle ? 'waiting' : 'running');
}

// ---- terminal ---------------------------------------------------------------

await document.fonts.load('14px "JetBrains Mono"').catch(() => {});
const { terminal, focus } = await open($('terminal'), {
  renderer: 'canvas',
  fontFamily: '"JetBrains Mono", ui-monospace, Menlo, monospace',
  fontSize: 13.5,
  lineHeight: 1.2,
  cursorStyle: 'block',
  scrollback: 5000,
  // The UART is a raw byte stream with no TTY layer: xv6 sends bare "\n".
  // Guests that already send "\r\n" are unaffected.
  convertEol: true,
  theme,
});
$('screen').addEventListener('mousedown', () => queueMicrotask(focus));

const note = (color: number, text: string) =>
  terminal.write(`\r\n\x1b[${color}m● ${text}\x1b[0m\r\n`);

// ---- emulator worker --------------------------------------------------------

const worker = new Worker(new URL('./emu.worker.ts', import.meta.url), { type: 'module' });
const send = (msg: ToWorker, transfer: Transferable[] = []) => worker.postMessage(msg, transfer);

terminal.onData((bytes) => {
  if (state === 'running' || state === 'waiting') send({ type: 'input', data: bytes });
});

worker.onmessage = (e: MessageEvent<FromWorker>) => {
  const msg = e.data;
  switch (msg.type) {
    case 'ready':
      setState('running');
      break;
    case 'output':
      terminal.write(msg.data);
      break;
    case 'stats':
      showStats(msg.stats);
      break;
    case 'exit':
      if (msg.status === 3) {
        setState('fault');
        note(31, msg.message);
      } else {
        setState('halted');
        note(msg.status === 2 ? 33 : 90, `${msg.message}. Press Reset to boot again.`);
      }
      break;
    case 'error':
      setState('fault');
      note(31, msg.message);
      break;
  }
};

let image: ArrayBuffer | null = null;
let disk: ArrayBuffer | null = null;

function boot(img: ArrayBuffer, diskImage: ArrayBuffer | null = null) {
  image = img;
  disk = diskImage;
  prevRegs = [];
  history.fill(0);
  setState('booting');
  terminal.write('\x1bc'); // full terminal reset
  // Fresh copies each boot: Reset starts from the pristine disk again.
  send({ type: 'boot', image: img.slice(0), disk: diskImage?.slice(0) });
  focus();
}

ui.run.onclick = () => {
  if (state === 'running' || state === 'waiting') {
    send({ type: 'pause' });
    setState('paused');
  } else if (state === 'paused') {
    send({ type: 'resume' });
    setState('running');
  }
  focus();
};
ui.step.onclick = () => send({ type: 'step' });
ui.reset.onclick = () => image && boot(image, disk);

// ---- guest picker -------------------------------------------------------------

const GUEST_KEY = 'riscv-emu.guest';

/** Bundled guests: a kernel image plus an optional virtio disk image. */
const GUESTS: Record<string, { kernel: string; disk?: string; hint: string }> = {
  'kernel.elf': { kernel: 'kernel.elf', hint: 'make web-assets' },
  'hello.elf': { kernel: 'hello.elf', hint: 'make web-assets' },
  xv6: { kernel: 'xv6-kernel.elf', disk: 'xv6-fs.img', hint: 'make xv6 web-assets' },
};

async function fetchAsset(name: string): Promise<ArrayBuffer | null> {
  const res = await fetch(`/${name}`);
  // Vite answers unknown paths with index.html; an HTML body means "missing".
  if (!res.ok || res.headers.get('content-type')?.includes('text/html')) return null;
  return res.arrayBuffer();
}

async function bootBundled(name: string) {
  try {
    localStorage.setItem(GUEST_KEY, name);
  } catch {
    /* storage may be unavailable; the choice just won't be remembered */
  }
  const guest = GUESTS[name] ?? GUESTS['kernel.elf'];
  send({ type: 'pause' }); // stop the previous guest while the new one loads
  const [kernel, diskImage] = await Promise.all([
    fetchAsset(guest.kernel),
    guest.disk ? fetchAsset(guest.disk) : Promise.resolve(null),
  ]);
  if (!kernel || (guest.disk && !diskImage)) {
    terminal.write('\x1bc');
    setState('halted');
    note(33, `${guest.kernel}${guest.disk ? ` / ${guest.disk}` : ''} not found. Run \`${guest.hint}\` first.`);
    return;
  }
  boot(kernel, diskImage);
}

ui.guest.onchange = () => {
  ui.guest.querySelector('option[data-custom]')?.remove();
  bootBundled(ui.guest.value);
};

ui.file.onchange = async () => {
  const file = ui.file.files?.[0];
  ui.file.value = '';
  if (!file) return;
  ui.guest.querySelector('option[data-custom]')?.remove();
  const opt = new Option(`${file.name} · your ELF`, '', true, true);
  opt.dataset.custom = '';
  ui.guest.add(opt);
  boot(await file.arrayBuffer());
};

addEventListener('resize', drawSpark);
drawSpark();

let initial = 'kernel.elf';
try {
  initial = localStorage.getItem(GUEST_KEY) ?? initial;
} catch {
  /* ignore */
}
if (!(initial in GUESTS)) initial = 'kernel.elf';
ui.guest.value = initial;
bootBundled(initial);
