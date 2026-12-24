import { open, type Theme } from 'rioterm';
import { evdevCode } from './keys';
import type { FromWorker, MachineConfig, Stats, ToWorker } from './protocol';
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
  regions: $('regions'),
  jit: $<HTMLInputElement>('jit'),
  tabs: $('tabs'),
  terminal: $('terminal'),
  display: $('display'),
  canvas: $<HTMLCanvasElement>('canvas'),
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
  ui.regions.textContent = s.regions.toLocaleString('en-US');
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
ui.terminal.addEventListener('mousedown', () => queueMicrotask(focus));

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
    case 'frame':
      drawFrame(msg.width, msg.height, msg.pixels);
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

// ---- screen: framebuffer, keyboard and pointer -----------------------------------

type View = 'terminal' | 'display';

function show(view: View) {
  ui.terminal.hidden = view !== 'terminal';
  ui.display.hidden = view !== 'display';
  for (const tab of ui.tabs.querySelectorAll<HTMLButtonElement>('[data-view]')) {
    tab.setAttribute('aria-selected', String(tab.dataset.view === view));
  }
  if (view === 'display') ui.canvas.focus();
  else focus();
}
ui.tabs.onclick = (e) => {
  const view = (e.target as HTMLElement).dataset.view;
  if (view) show(view as View);
};

const screenContext = ui.canvas.getContext('2d')!;

function drawFrame(width: number, height: number, pixels: Uint8Array) {
  if (ui.canvas.width !== width || ui.canvas.height !== height) {
    ui.canvas.width = width;
    ui.canvas.height = height;
  }
  screenContext.putImageData(new ImageData(new Uint8ClampedArray(pixels.buffer as ArrayBuffer), width, height), 0, 0);
  if (ui.tabs.hidden) {
    // First pixels since boot: this guest has a screen.
    ui.tabs.hidden = false;
    if (current?.graphical) show('display');
  }
}

for (const type of ['keydown', 'keyup'] as const) {
  ui.canvas.addEventListener(type, (e) => {
    const code = evdevCode(e.code);
    // Leave browser shortcuts alone; the guest does its own key repeat.
    if (code === undefined || e.metaKey) return;
    e.preventDefault();
    if (!e.repeat) send({ type: 'key', code, down: type === 'keydown' });
  });
}

function sendPointer(e: PointerEvent) {
  const box = ui.canvas.getBoundingClientRect();
  send({ type: 'pointer', x: (e.clientX - box.left) / box.width, y: (e.clientY - box.top) / box.height, pressed: (e.buttons & 1) !== 0 });
}
ui.canvas.addEventListener('pointerdown', (e) => {
  e.preventDefault(); // or the default action may move focus elsewhere
  ui.canvas.focus();
  ui.canvas.setPointerCapture(e.pointerId);
  sendPointer(e);
});
ui.canvas.addEventListener('pointermove', sendPointer);
ui.canvas.addEventListener('pointerup', sendPointer);

// ---- booting ------------------------------------------------------------------------

type Guest = Omit<MachineConfig, 'jit' | 'network'> & {
  /** Switch to the screen as soon as something is drawn on it. */
  graphical?: boolean;
};
let current: Guest | null = null;

/** `?net=ws://host:port` plugs the network card into a relay. */
const network = new URLSearchParams(location.search).get('net') ?? undefined;

function boot(guest: Guest) {
  current = guest;
  prevRegs = [];
  history.fill(0);
  setState('booting');
  ui.tabs.hidden = true;
  show('terminal');
  terminal.write('\x1bc'); // full terminal reset
  // Messages are copied, so Reset starts from the pristine disk again.
  const { graphical: _, ...machine } = guest;
  send({ type: 'boot', machine: { ...machine, jit: ui.jit.checked, network } });
}

ui.run.onclick = () => {
  if (state === 'running' || state === 'waiting') {
    send({ type: 'pause' });
    setState('paused');
  } else if (state === 'paused') {
    send({ type: 'resume' });
    setState('running');
  }
  show(ui.display.hidden ? 'terminal' : 'display');
};
ui.step.onclick = () => send({ type: 'step' });
ui.reset.onclick = () => current && boot(current);

// ---- guest picker -------------------------------------------------------------

const GUEST_KEY = 'riscv-emu.guest';

interface Bundle {
  /** Asset names; see `make web-assets`. */
  image: string;
  disk?: string;
  firmware?: string;
  initrd?: string;
  cmdline?: string;
  memoryMB?: number;
  graphical?: boolean;
  hint?: string;
}

const GUESTS: Record<string, Bundle> = {
  'kernel.elf': { image: 'kernel.elf' },
  'hello.elf': { image: 'hello.elf' },
  'devices.elf': { image: 'devices.elf', firmware: 'opensbi.bin', graphical: true },
  xv6: { image: 'xv6-kernel.elf', disk: 'xv6-fs.img', hint: 'make xv6 web-assets' },
  linux: {
    image: 'linux-Image',
    firmware: 'opensbi.bin',
    initrd: 'linux-initramfs.cpio.gz',
    cmdline: 'console=tty0 console=ttyS0 fbcon=font:VGA8x8',
    memoryMB: 256,
    hint: 'make linux web-assets',
  },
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
  const parts = ['image', 'disk', 'firmware', 'initrd'] as const;
  const files = await Promise.all(parts.map((p) => (guest[p] ? fetchAsset(guest[p]) : undefined)));
  if (ui.guest.value !== name) return; // another guest was picked meanwhile
  const missing = parts.filter((_, i) => files[i] === null).map((p) => guest[p]);
  if (missing.length) {
    current = null;
    ui.tabs.hidden = true;
    show('terminal');
    terminal.write('\x1bc');
    setState('halted');
    ui.reset.disabled = true;
    note(33, `${missing.join(', ')} not found. Run \`${guest.hint ?? 'make web-assets'}\` first.`);
    return;
  }
  const [image, disk, firmware, initrd] = files.map((f) => f ?? undefined);
  boot({ image: image!, disk, firmware, initrd, cmdline: guest.cmdline, memoryMB: guest.memoryMB, graphical: guest.graphical });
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
  boot({ image: await file.arrayBuffer(), graphical: true });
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
