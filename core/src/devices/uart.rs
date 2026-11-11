use std::collections::VecDeque;

// Register offsets (byte-wide registers, like QEMU's virt UART).
const RBR_THR_DLL: u64 = 0; // receive buffer / transmit holding / divisor low
const IER_DLM: u64 = 1; // interrupt enable / divisor high
const IIR_FCR: u64 = 2; // interrupt identification / FIFO control
const LCR: u64 = 3; // line control (bit 7 = DLAB)
const MCR: u64 = 4; // modem control
const LSR: u64 = 5; // line status
const MSR: u64 = 6; // modem status
const SCR: u64 = 7; // scratch

const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THR_EMPTY: u8 = 1 << 5;
const LSR_TX_IDLE: u8 = 1 << 6;

/// A minimal NS16550A. Transmit is instant, receive comes from `push_input`.
/// Interrupts arrive in a later milestone (needs the PLIC).
pub struct Uart {
    output: Vec<u8>,
    input: VecDeque<u8>,
    ier: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    dll: u8,
    dlm: u8,
    /// Line-status reads that found no input. Used as an "idle" hint.
    pub empty_polls: u32,
}

impl Default for Uart {
    fn default() -> Self {
        Self::new()
    }
}

impl Uart {
    pub fn new() -> Self {
        Uart {
            output: Vec::new(),
            input: VecDeque::new(),
            ier: 0,
            lcr: 0,
            mcr: 0,
            scr: 0,
            dll: 0,
            dlm: 0,
            empty_polls: 0,
        }
    }

    fn dlab(&self) -> bool {
        self.lcr & 0x80 != 0
    }

    pub fn read(&mut self, offset: u64) -> u8 {
        match offset {
            RBR_THR_DLL if self.dlab() => self.dll,
            RBR_THR_DLL => self.input.pop_front().unwrap_or(0),
            IER_DLM if self.dlab() => self.dlm,
            IER_DLM => self.ier,
            IIR_FCR => 0xc1, // FIFOs enabled, no interrupt pending
            LCR => self.lcr,
            MCR => self.mcr,
            LSR => {
                let ready = !self.input.is_empty();
                if ready {
                    self.empty_polls = 0;
                } else {
                    self.empty_polls += 1;
                }
                LSR_THR_EMPTY | LSR_TX_IDLE | if ready { LSR_DATA_READY } else { 0 }
            }
            MSR => 0,
            SCR => self.scr,
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u64, value: u8) {
        match offset {
            RBR_THR_DLL if self.dlab() => self.dll = value,
            RBR_THR_DLL => self.output.push(value),
            IER_DLM if self.dlab() => self.dlm = value,
            IER_DLM => self.ier = value,
            LCR => self.lcr = value,
            MCR => self.mcr = value,
            SCR => self.scr = value,
            _ => {}
        }
    }

    pub fn push_input(&mut self, bytes: &[u8]) {
        self.input.extend(bytes);
        self.empty_polls = 0;
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }
}
