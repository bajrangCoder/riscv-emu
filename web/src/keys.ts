// Browser KeyboardEvent.code -> Linux evdev key code, which is what
// virtio-input speaks.

const codes: Record<string, number> = {
  Escape: 1, Minus: 12, Equal: 13, Backspace: 14, Tab: 15, BracketLeft: 26, BracketRight: 27, Enter: 28,
  ControlLeft: 29, Semicolon: 39, Quote: 40, Backquote: 41, ShiftLeft: 42, Backslash: 43, Comma: 51,
  Period: 52, Slash: 53, ShiftRight: 54, AltLeft: 56, Space: 57, CapsLock: 58, NumpadEnter: 96,
  ControlRight: 97, AltRight: 100, Home: 102, ArrowUp: 103, PageUp: 104, ArrowLeft: 105, ArrowRight: 106,
  End: 107, ArrowDown: 108, PageDown: 109, Insert: 110, Delete: 111, MetaLeft: 125, MetaRight: 126,
};

/** Keys with consecutive codes. */
const row = (first: number, names: string[]) => names.forEach((n, i) => (codes[n] = first + i));
row(2, [...'1234567890'].map((d) => `Digit${d}`));
row(16, [...'QWERTYUIOP'].map((l) => `Key${l}`));
row(30, [...'ASDFGHJKL'].map((l) => `Key${l}`));
row(44, [...'ZXCVBNM'].map((l) => `Key${l}`));
row(59, Array.from({ length: 10 }, (_, i) => `F${i + 1}`));
row(87, ['F11', 'F12']);

export const evdevCode = (code: string): number | undefined => codes[code];
