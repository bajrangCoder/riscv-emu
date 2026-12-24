//! Just-in-time translation of hot guest code to WebAssembly.
//!
//! When the emulator itself runs as WebAssembly, it can generate new modules
//! and have the host instantiate them against its own memory and function
//! table. The unit of translation is a *region*: every basic block reachable
//! from a hot entry point by direct jumps without leaving its 4 KiB page.
//! Loops therefore run entirely inside one generated function, with guest
//! registers in wasm locals.
//!
//! A region is the function `f(cpu, budget) -> budget left`:
//!
//! ```text
//! load the guest registers it uses into locals
//! block $exit
//!   loop $top                     ;; dispatch: br_table on $bb
//!     block ... block  br_table  end  <block 0>  end  <block 1> ...
//! store the registers it wrote, and pc
//! ```
//!
//! RAM accesses are inlined against [`DirectMap`]. Everything unusual calls
//! back into the interpreter: device accesses and page faults through
//! [`load`] and [`store`], atomics and most floating point through [`exec`].
//! An instruction that faults, or that the translator doesn't handle, ends
//! the region *before* executing it, and the interpreter takes over there.
//! So traps have exactly one implementation.
//!
//! Generation is plain byte pushing and works on any target; only running
//! the result needs a wasm host, supplied as [`Host`].

use crate::cpu::Cpu;
use crate::csr;
use crate::decode::{compressed_table, imm_b, imm_i, imm_j, imm_s, imm_u};
use crate::mmu::{Access, Direct, DirectMap, CONTEXTS};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::mem::{offset_of, size_of};

/// How generated modules become callable functions.
#[derive(Clone, Copy)]
pub struct Host {
    /// Instantiate a module (imports `e.m` memory and `e.t` table, exports
    /// `f`) and return `f`'s index in the function table.
    pub install: fn(&[u8]) -> Option<usize>,
    pub remove: fn(usize),
}

/// Arrivals at an entry point before it is worth translating.
pub const HOT: u16 = 200;
const MAX_INSTRUCTIONS: usize = 400;
const MAX_BLOCKS: usize = 64;
/// Start over beyond this many live regions.
const MAX_REGIONS: usize = 16_384;
/// Longest stay in generated code, in instructions: bounds interrupt latency.
pub const SLICE: u64 = 10_000;

const PAGE: usize = 4096;

/// Set by the callbacks for generated code to act on.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Outcome {
    #[default]
    Done = 0,
    /// Not executed: leave, and interpret this instruction.
    Interpret = 1,
    /// Executed, but leave: a device needs attention or code was modified.
    Leave = 2,
}

/// Region identity. The same physical code can be mapped at several
/// addresses, and inlined accesses depend on the data context.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
struct Key {
    pc: u64,
    /// Offset in RAM.
    at: usize,
    context: usize,
}

#[derive(Clone, Copy, Default)]
struct Cached {
    key: Key,
    region: Option<usize>,
}

const CACHE: usize = 8192;

pub struct Jit {
    host: Host,
    hot: u16,
    /// `None`: tried, but the entry instruction can't be translated.
    regions: HashMap<Key, Option<usize>>,
    by_page: HashMap<usize, Vec<Key>>,
    /// Direct-mapped front of `regions`.
    cache: Vec<Cached>,
    heat: Vec<u16>,
    pub compiled: u64,
    /// Instructions retired in generated code.
    pub retired: u64,
}

fn slot(key: &Key, size: usize) -> usize {
    ((key.at >> 1) ^ (key.at >> 14) ^ key.context << 9) & (size - 1)
}

impl Jit {
    /// Translate an entry point on its `hot`th arrival.
    pub fn new(host: Host, hot: u16) -> Self {
        // An entry's default key has pc 0, which is never in RAM.
        Jit {
            host,
            hot,
            regions: HashMap::new(),
            by_page: HashMap::new(),
            cache: vec![Cached::default(); CACHE],
            heat: vec![0; 1 << 16],
            compiled: 0,
            retired: 0,
        }
    }

    /// The function for the region at the current pc, translating it if hot.
    #[inline]
    pub fn region(&mut self, cpu: &mut Cpu) -> Option<usize> {
        let at = cpu.pc_in_ram()?;
        let key = Key { pc: cpu.pc, at, context: cpu.data_context };
        let cached = self.cache[slot(&key, CACHE)];
        if cached.key == key {
            return cached.region;
        }
        self.find(key, cpu)
    }

    fn find(&mut self, key: Key, cpu: &mut Cpu) -> Option<usize> {
        let region = match self.regions.get(&key) {
            Some(r) => *r,
            None => {
                let heat = &mut self.heat[slot(&key, 1 << 16)];
                *heat += 1;
                if *heat < self.hot {
                    return None;
                }
                *heat = 0;
                self.translate(key, cpu)
            }
        };
        self.cache[slot(&key, CACHE)] = Cached { key, region };
        region
    }

    fn translate(&mut self, key: Key, cpu: &mut Cpu) -> Option<usize> {
        if self.regions.len() >= MAX_REGIONS {
            self.clear();
        }
        let start = key.at & !(PAGE - 1);
        let page: &[u8; PAGE] = cpu.bus.dram[start..start + PAGE].try_into().unwrap();
        let layout = Layout::of(cpu, key.context);
        let region = generate(page, key.pc, &layout).and_then(|module| (self.host.install)(&module));
        self.compiled += region.is_some() as u64;
        self.regions.insert(key, region);
        self.by_page.entry(start >> 12).or_default().push(key);
        cpu.bus.code.mark(start >> 12);
        cpu.direct.flush_stores(); // stores to this page must now be seen
        region
    }

    /// Drop the regions of pages that have been written to.
    pub fn invalidate(&mut self, pages: &[usize]) {
        for page in pages {
            for key in self.by_page.remove(page).unwrap_or_default() {
                if let Some(f) = self.regions.remove(&key).flatten() {
                    (self.host.remove)(f);
                }
                self.cache[slot(&key, CACHE)] = Cached::default();
            }
        }
    }

    pub fn clear(&mut self) {
        for f in self.regions.drain().filter_map(|(_, r)| r) {
            (self.host.remove)(f);
        }
        self.by_page.clear();
        self.cache.fill(Cached::default());
    }
}

impl Drop for Jit {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Enter a region. Returns the number of instructions it retired.
pub fn enter(cpu: &mut Cpu, region: usize, budget: u32) -> u32 {
    cpu.jit_outcome = Outcome::Done;
    // SAFETY: `region` came from `Host::install`, which put a function of
    // this type there. Function pointers are table indices on wasm32.
    let f: extern "C" fn(*mut Cpu, i32) -> i32 = unsafe { std::mem::transmute(region) };
    budget.wrapping_sub(f(cpu, budget as i32) as u32)
}

// ---- callbacks from generated code ------------------------------------------------------

/// Load kinds, as in the instruction's funct3.
extern "C" fn load(cpu: &mut Cpu, va: u64, funct3: u32) -> u64 {
    match cpu.read(va, 1 << (funct3 & 3)) {
        Ok(v) => {
            cpu.jit_outcome = if cpu.bus.attention { Outcome::Leave } else { Outcome::Done };
            match funct3 {
                0 => v as i8 as u64,
                1 => v as i16 as u64,
                2 => v as i32 as u64,
                _ => v,
            }
        }
        Err(_) => {
            cpu.jit_outcome = Outcome::Interpret;
            0
        }
    }
}

extern "C" fn store(cpu: &mut Cpu, va: u64, value: u64, funct3: u32) {
    cpu.jit_outcome = match cpu.write(va, 1 << funct3, value) {
        Ok(()) if cpu.bus.attention || !cpu.bus.code.stale.is_empty() => Outcome::Leave,
        Ok(()) => Outcome::Done,
        Err(_) => Outcome::Interpret,
    };
}

/// Interpret one non-jump instruction against the registers in memory.
extern "C" fn exec(cpu: &mut Cpu, inst: u32) {
    let result = cpu.execute(inst, 4);
    cpu.regs[0] = 0;
    cpu.jit_outcome = match result {
        Ok(()) if cpu.bus.attention || !cpu.bus.code.stale.is_empty() => Outcome::Leave,
        Ok(()) => Outcome::Done,
        Err(_) => Outcome::Interpret,
    };
}

/// Addresses and table indices baked into generated code.
struct Layout {
    /// Linear-memory address of the load and store tables for this context.
    loads: u32,
    stores: u32,
    mstatus: u32,
    fcsr: u32,
    load: u32,
    store: u32,
    exec: u32,
}

impl Layout {
    fn of(cpu: &Cpu, context: usize) -> Layout {
        debug_assert!(context < CONTEXTS);
        let direct = &*cpu.direct as *const DirectMap as usize;
        Layout {
            loads: (direct + DirectMap::table_offset(Access::Load, context)) as u32,
            stores: (direct + DirectMap::table_offset(Access::Store, context)) as u32,
            mstatus: cpu.csr.address(csr::MSTATUS) as u32,
            fcsr: cpu.csr.address(csr::FCSR) as u32,
            load: load as *const () as usize as u32,
            store: store as *const () as usize as u32,
            exec: exec as *const () as usize as u32,
        }
    }
}

// ---- finding the region ---------------------------------------------------------------------

/// The instruction at `at`, expanded to 32 bits, and its length. `None` if
/// it is illegal or continues on the next page.
fn decode(page: &[u8; PAGE], at: usize) -> Option<(u32, usize)> {
    let half = |i: usize| Some(u16::from_le_bytes(page.get(i..i + 2)?.try_into().unwrap()) as u32);
    let lo = half(at)?;
    if lo & 3 == 3 {
        return Some((lo | half(at + 2)? << 16, 4));
    }
    match compressed_table()[lo as usize] {
        0 => None,
        inst => Some((inst, 2)),
    }
}

enum Flow {
    Next,
    Branch,
    Jump,
    JumpRegister,
    /// Left to the interpreter.
    Stop,
}

fn flow(inst: u32) -> Flow {
    let (f3, f7) = ((inst >> 12) & 7, inst >> 25);
    let translated = match inst & 0x7f {
        0x63 if f3 != 2 && f3 != 3 => return Flow::Branch,
        0x6f => return Flow::Jump,
        0x67 => return Flow::JumpRegister,
        0x37 | 0x17 | 0x0f | 0x13 | 0x2f | 0x07 | 0x27 | 0x43 | 0x47 | 0x4b | 0x4f | 0x53 => true,
        0x03 => f3 != 7,
        0x23 => f3 <= 3,
        0x1b => matches!(f3, 0 | 1 | 5),
        0x33 => f7 == 1 || f7 == 0 || (f7 == 0x20 && matches!(f3, 0 | 5)),
        0x3b => match f7 {
            1 => f3 == 0 || f3 >= 4,
            0 => matches!(f3, 0 | 1 | 5),
            0x20 => matches!(f3, 0 | 5),
            _ => false,
        },
        _ => false, // SYSTEM and anything unknown
    };
    if translated {
        Flow::Next
    } else {
        Flow::Stop
    }
}

/// Direct jump target of the instruction at `at`, if inside the page.
fn target(inst: u32, at: usize) -> Option<usize> {
    let offset = match flow(inst) {
        Flow::Branch => imm_b(inst),
        Flow::Jump => imm_j(inst),
        _ => return None,
    };
    let to = (at as u64).wrapping_add(offset) as usize;
    (to < PAGE).then_some(to)
}

struct Block {
    at: usize,
    /// `(offset, instruction, length)`
    body: Vec<(usize, u32, usize)>,
    /// Where the body ends without a jump: the next offset.
    end: usize,
}

/// Basic blocks reachable from `entry`, which comes first.
fn blocks(page: &[u8; PAGE], entry: usize) -> Vec<Block> {
    let mut leaders = BTreeSet::new();
    let mut decoded: BTreeMap<usize, (u32, usize)> = BTreeMap::new();
    let mut work = std::collections::VecDeque::from([entry]);
    while let Some(leader) = work.pop_front() {
        if leaders.len() >= MAX_BLOCKS || decoded.len() >= MAX_INSTRUCTIONS || !leaders.insert(leader) {
            continue;
        }
        let mut at = leader;
        while let Some((inst, len)) = decode(page, at) {
            let kind = flow(inst);
            if matches!(kind, Flow::Stop) || decoded.insert(at, (inst, len)).is_some() {
                break;
            }
            work.extend(target(inst, at));
            at += len;
            match kind {
                Flow::Next if decoded.len() < MAX_INSTRUCTIONS => {}
                Flow::Branch => {
                    work.push_back(at);
                    break;
                }
                _ => break,
            }
        }
    }

    let mut order: Vec<usize> = leaders.iter().copied().filter(|&l| l != entry).collect();
    order.insert(0, entry);
    order
        .into_iter()
        .map(|leader| {
            let mut body = Vec::new();
            let mut at = leader;
            while let Some(&(inst, len)) = decoded.get(&at) {
                body.push((at, inst, len));
                at += len;
                if !matches!(flow(inst), Flow::Next) || leaders.contains(&at) {
                    break;
                }
            }
            Block { at: leader, body, end: at }
        })
        .collect()
}

// ---- code generation ----------------------------------------------------------------------------

/// WebAssembly opcodes used below.
mod op {
    pub const BLOCK: u8 = 0x02;
    pub const LOOP: u8 = 0x03;
    pub const IF: u8 = 0x04;
    pub const ELSE: u8 = 0x05;
    pub const END: u8 = 0x0b;
    pub const BR: u8 = 0x0c;
    pub const BR_TABLE: u8 = 0x0e;
    pub const CALL_INDIRECT: u8 = 0x11;
    pub const LOCAL_GET: u8 = 0x20;
    pub const LOCAL_SET: u8 = 0x21;
    pub const LOCAL_TEE: u8 = 0x22;
    pub const I32_LOAD: u8 = 0x28;
    pub const I64_LOAD: u8 = 0x29;
    pub const F64_LOAD: u8 = 0x2b;
    pub const I64_LOAD8_S: u8 = 0x30;
    pub const I32_STORE: u8 = 0x36;
    pub const I64_STORE: u8 = 0x37;
    pub const I32_CONST: u8 = 0x41;
    pub const I64_CONST: u8 = 0x42;
    pub const I32_EQ: u8 = 0x46;
    pub const I32_LE_S: u8 = 0x4c;
    pub const I64_EQZ: u8 = 0x50;
    pub const I64_EQ: u8 = 0x51;
    pub const I64_LT_S: u8 = 0x53;
    pub const I64_LT_U: u8 = 0x54;
    pub const I32_ADD: u8 = 0x6a;
    pub const I32_SUB: u8 = 0x6b;
    pub const I32_AND: u8 = 0x71;
    pub const I32_SHL: u8 = 0x74;
    pub const I32_SHR_S: u8 = 0x75;
    pub const I32_SHR_U: u8 = 0x76;
    pub const I32_MUL: u8 = 0x6c;
    pub const I64_ADD: u8 = 0x7c;
    pub const I64_SUB: u8 = 0x7d;
    pub const I64_MUL: u8 = 0x7e;
    pub const I64_DIV_S: u8 = 0x7f;
    pub const I64_DIV_U: u8 = 0x80;
    pub const I64_REM_S: u8 = 0x81;
    pub const I64_REM_U: u8 = 0x82;
    pub const I64_AND: u8 = 0x83;
    pub const I64_OR: u8 = 0x84;
    pub const I64_XOR: u8 = 0x85;
    pub const I64_SHL: u8 = 0x86;
    pub const I64_SHR_S: u8 = 0x87;
    pub const I64_SHR_U: u8 = 0x88;
    pub const F64_ADD: u8 = 0xa0;
    pub const I32_WRAP: u8 = 0xa7;
    pub const I64_EXTEND_I32_S: u8 = 0xac;
    pub const I64_EXTEND_I32_U: u8 = 0xad;
    pub const I64_REINTERPRET_F64: u8 = 0xbd;
}

const VOID: u8 = 0x40;
const I32: u8 = 0x7f;
const I64: u8 = 0x7e;

// Function types, in type-section order.
const TYPE_REGION: u32 = 0;
const TYPE_LOAD: u32 = 1;
const TYPE_STORE: u32 = 2;
const TYPE_EXEC: u32 = 3;

// Locals. Guest registers follow, in order of first use.
const CPU: u32 = 0;
const BUDGET: u32 = 1;
const BB: u32 = 2;
const ENTRY: u32 = 3;
const PC: u32 = 4;
const VA: u32 = 5;
const TMP: u32 = 6;
const FIRST_REG: u32 = 7;

fn leb(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn sleb(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = v as u8 & 0x7f;
        v >>= 7;
        if (v == 0 && byte & 0x40 == 0) || (v == -1 && byte & 0x40 != 0) {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

struct Gen<'a> {
    code: Vec<u8>,
    layout: &'a Layout,
    /// Virtual address of the page.
    page_va: u64,
    /// Block index by offset.
    index: HashMap<usize, usize>,
    blocks: usize,
    /// Block being generated, and wasm nesting depth inside it.
    current: usize,
    depth: usize,
    /// Local of each guest register, 0 if not used yet.
    locals: [u32; 32],
    used: Vec<usize>,
    written: [bool; 32],
}

/// Translate the region entered at `pc`; `page` is the page it lies in.
/// `None` if not even the first instruction can be translated.
fn generate(page: &[u8; PAGE], pc: u64, layout: &Layout) -> Option<Vec<u8>> {
    let blocks = blocks(page, pc as usize & (PAGE - 1));
    if blocks[0].body.is_empty() {
        return None;
    }
    let mut g = Gen {
        code: Vec::new(),
        layout,
        page_va: pc & !(PAGE as u64 - 1),
        index: blocks.iter().enumerate().map(|(i, b)| (b.at, i)).collect(),
        blocks: blocks.len(),
        current: 0,
        depth: 0,
        locals: [0; 32],
        used: Vec::new(),
        written: [false; 32],
    };
    for (i, b) in blocks.iter().enumerate() {
        g.current = i;
        g.block(b);
        g.op(op::END); // the wasm block whose label is block i + 1 (or the loop's end)
    }
    Some(g.finish())
}

impl Gen<'_> {
    // -- small emitters --

    fn op(&mut self, o: u8) {
        self.code.push(o);
    }
    fn ops(&mut self, o: &[u8]) {
        self.code.extend_from_slice(o);
    }
    fn op_u(&mut self, o: u8, v: u32) {
        self.code.push(o);
        leb(&mut self.code, v as u64);
    }
    fn local_get(&mut self, l: u32) {
        self.op_u(op::LOCAL_GET, l);
    }
    fn local_set(&mut self, l: u32) {
        self.op_u(op::LOCAL_SET, l);
    }
    fn local_tee(&mut self, l: u32) {
        self.op_u(op::LOCAL_TEE, l);
    }
    fn i32(&mut self, v: i32) {
        self.code.push(op::I32_CONST);
        sleb(&mut self.code, v as i64);
    }
    fn i64(&mut self, v: u64) {
        self.code.push(op::I64_CONST);
        sleb(&mut self.code, v as i64);
    }
    /// A memory instruction with a constant offset. Alignment is only a hint.
    fn mem(&mut self, o: u8, offset: u32) {
        self.ops(&[o, 0]);
        leb(&mut self.code, offset as u64);
    }
    fn open(&mut self, o: u8, result: u8) {
        self.ops(&[o, result]);
        self.depth += 1;
    }
    fn end(&mut self) {
        self.op(op::END);
        self.depth -= 1;
    }
    fn call(&mut self, function: u32, ty: u32) {
        self.i32(function as i32);
        self.op_u(op::CALL_INDIRECT, ty);
        self.op(0); // table 0
    }

    // -- guest registers --

    fn local(&mut self, r: usize) -> u32 {
        if self.locals[r] == 0 {
            self.locals[r] = FIRST_REG + self.used.len() as u32;
            self.used.push(r);
        }
        self.locals[r]
    }
    fn get(&mut self, r: usize) {
        if r == 0 {
            self.i64(0);
        } else {
            let l = self.local(r);
            self.local_get(l);
        }
    }
    /// Push the low 32 bits.
    fn get32(&mut self, r: usize) {
        self.get(r);
        self.op(op::I32_WRAP);
    }
    /// Pop into `r`. (Not for x0; instructions without effect are skipped.)
    fn set(&mut self, r: usize) {
        self.written[r] = true;
        let l = self.local(r);
        self.local_set(l);
    }
    fn set32(&mut self, r: usize) {
        self.op(op::I64_EXTEND_I32_S);
        self.set(r);
    }
    fn reg_offset(r: usize) -> u32 {
        (offset_of!(Cpu, regs) + 8 * r) as u32
    }

    // -- control flow --

    fn retire(&mut self, n: usize) {
        if n > 0 {
            self.local_get(BUDGET);
            self.i32(n as i32);
            self.op(op::I32_SUB);
            self.local_set(BUDGET);
        }
    }
    fn br_exit(&mut self) {
        self.op_u(op::BR, (self.depth + self.blocks - self.current) as u32);
    }
    /// Leave the region with a constant pc.
    fn exit(&mut self, pc: u64) {
        self.i64(pc);
        self.local_set(PC);
        self.br_exit();
    }
    /// Continue at `to`, in this region if it is part of it.
    fn goto(&mut self, to: u64) {
        let offset = to.wrapping_sub(self.page_va);
        let Some(&block) = (offset < PAGE as u64).then(|| self.index.get(&(offset as usize))).flatten() else {
            return self.exit(to);
        };
        if block == self.current + 1 && self.depth == 0 {
            return; // falls through
        }
        self.local_get(BUDGET);
        self.i32(0);
        self.op(op::I32_LE_S);
        self.open(op::IF, VOID);
        self.exit(to);
        self.end();
        self.i32(block as i32);
        self.local_set(BB);
        self.op_u(op::BR, (self.depth + self.blocks - 1 - self.current) as u32);
        // $top
    }

    /// After a callback: leave if it says so. `done` instructions of this
    /// block came before the current one. `on_leave` finishes its effects.
    fn check(&mut self, done: usize, pc: u64, next: u64, on_leave: impl FnOnce(&mut Self)) {
        let outcome = offset_of!(Cpu, jit_outcome) as u32;
        self.local_get(CPU);
        self.mem(op::I32_LOAD, outcome);
        self.open(op::IF, VOID);
        self.local_get(CPU);
        self.mem(op::I32_LOAD, outcome);
        self.i32(Outcome::Interpret as i32);
        self.op(op::I32_EQ);
        self.open(op::IF, VOID);
        self.retire(done);
        self.exit(pc);
        self.end();
        on_leave(self);
        self.retire(done + 1);
        self.exit(next);
        self.end();
    }

    fn block(&mut self, b: &Block) {
        let count = b.body.len();
        for (i, &(at, inst, len)) in b.body.iter().enumerate() {
            let pc = self.page_va + at as u64;
            let next = pc + len as u64;
            let (rd, rs1, rs2) = ((inst >> 7) as usize & 31, (inst >> 15) as usize & 31, (inst >> 20) as usize & 31);
            match flow(inst) {
                Flow::Next => self.instruction(inst, i, pc, next),
                Flow::Branch => {
                    self.retire(count);
                    self.condition(inst, rs1, rs2);
                    self.open(op::IF, VOID);
                    self.goto(pc.wrapping_add(imm_b(inst)));
                    self.end();
                    return self.goto(next);
                }
                Flow::Jump => {
                    self.retire(count);
                    if rd != 0 {
                        self.i64(next);
                        self.set(rd);
                    }
                    return self.goto(pc.wrapping_add(imm_j(inst)));
                }
                Flow::JumpRegister => {
                    self.retire(count);
                    self.get(rs1);
                    self.i64(imm_i(inst));
                    self.op(op::I64_ADD);
                    self.i64(!1);
                    self.op(op::I64_AND);
                    self.local_set(PC);
                    if rd != 0 {
                        self.i64(next);
                        self.set(rd);
                    }
                    return self.br_exit();
                }
                Flow::Stop => unreachable!("never part of a block"),
            }
        }
        self.retire(count);
        let next = self.page_va + b.end as u64;
        // An empty block ends where it starts, and must not loop to itself.
        if count > 0 && self.index.contains_key(&b.end) {
            return self.goto(next);
        }
        // The interpreter has to deal with whatever comes next.
        self.local_get(CPU);
        self.i32(Outcome::Interpret as i32);
        self.mem(op::I32_STORE, offset_of!(Cpu, jit_outcome) as u32);
        self.exit(next);
    }

    fn condition(&mut self, inst: u32, rs1: usize, rs2: usize) {
        self.get(rs1);
        self.get(rs2);
        // eq ne - - lt ge ltu geu; wasm: eq 51, ne 52, lt_s 53, lt_u 54, ge_s 59, ge_u 5a
        self.op([0x51, 0x52, 0, 0, op::I64_LT_S, 0x59, op::I64_LT_U, 0x5a][(inst >> 12) as usize & 7]);
    }

    // -- instructions --

    fn instruction(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rd, rs1, rs2) = ((inst >> 7) as usize & 31, (inst >> 15) as usize & 31, (inst >> 20) as usize & 31);
        let (f3, f7) = ((inst >> 12) & 7, inst >> 25);
        let opcode = inst & 0x7f;
        match opcode {
            0x03 => return self.load(inst, done, pc, next),
            0x23 => return self.store(inst, done, pc, next),
            0x07 if f3 == 2 || f3 == 3 => return self.float_load(inst, done, pc, next),
            0x27 if f3 == 2 || f3 == 3 => return self.float_store(inst, done, pc, next),
            0x53 if f7 & 0x73 == 1 && matches!(f3, 0 | 7) => return self.float_arithmetic(inst, done, pc, next),
            0x2f | 0x07 | 0x27 | 0x43 | 0x47 | 0x4b | 0x4f | 0x53 => return self.interpret(inst, done, pc, next),
            0x0f => return, // fences: one hart, and stale code is tracked precisely
            _ if rd == 0 => return,
            _ => {}
        }
        match opcode {
            0x37 => {
                self.i64(imm_u(inst));
                self.set(rd);
            }
            0x17 => {
                self.i64(pc.wrapping_add(imm_u(inst)));
                self.set(rd);
            }
            // OP-IMM
            0x13 => {
                self.get(rs1);
                let shift = (inst >> 20) as u64 & 63;
                match f3 {
                    1 => self.i64(shift),
                    5 => self.i64(shift),
                    _ => self.i64(imm_i(inst)),
                }
                self.alu(f3, f3 == 5 && inst >> 30 & 1 == 1);
                self.set(rd);
            }
            // OP
            0x33 if f7 == 1 => match f3 {
                1..=3 => self.interpret(inst, done, pc, next), // high half of a product
                _ => self.multiply_divide(f3, rd, rs1, rs2, false),
            },
            0x33 => {
                self.get(rs1);
                self.get(rs2);
                self.alu(if f7 == 0x20 && f3 == 0 { 8 } else { f3 }, f7 == 0x20);
                self.set(rd);
            }
            // OP-IMM-32
            0x1b => {
                self.get32(rs1);
                self.i32(if f3 == 0 { imm_i(inst) as i32 } else { (inst >> 20) as i32 & 31 });
                self.op(match (f3, inst >> 30 & 1) {
                    (0, _) => op::I32_ADD,
                    (1, _) => op::I32_SHL,
                    (_, 0) => op::I32_SHR_U,
                    _ => op::I32_SHR_S,
                });
                self.set32(rd);
            }
            // OP-32
            _ if f7 == 1 => self.multiply_divide(f3, rd, rs1, rs2, true),
            _ => {
                self.get32(rs1);
                self.get32(rs2);
                self.op(match (f3, f7) {
                    (0, 0) => op::I32_ADD,
                    (0, _) => op::I32_SUB,
                    (1, _) => op::I32_SHL,
                    (_, 0) => op::I32_SHR_U,
                    _ => op::I32_SHR_S,
                });
                self.set32(rd);
            }
        }
    }

    /// 64-bit ALU operation by funct3 (8 = subtract). wasm shifts mask their
    /// count exactly like RISC-V's.
    fn alu(&mut self, f3: u32, arithmetic: bool) {
        match f3 {
            0 => self.op(op::I64_ADD),
            1 => self.op(op::I64_SHL),
            2 => self.ops(&[op::I64_LT_S, op::I64_EXTEND_I32_U]),
            3 => self.ops(&[op::I64_LT_U, op::I64_EXTEND_I32_U]),
            4 => self.op(op::I64_XOR),
            5 if arithmetic => self.op(op::I64_SHR_S),
            5 => self.op(op::I64_SHR_U),
            6 => self.op(op::I64_OR),
            7 => self.op(op::I64_AND),
            _ => self.op(op::I64_SUB),
        }
    }

    /// MUL, DIV, DIVU, REM, REMU. RISC-V defines what wasm traps on:
    /// x / 0 = -1, x % 0 = x, and MIN / -1 wraps.
    fn multiply_divide(&mut self, f3: u32, rd: usize, rs1: usize, rs2: usize, word: bool) {
        if f3 == 0 {
            if word {
                self.get32(rs1);
                self.get32(rs2);
                self.op(op::I32_MUL);
                return self.set32(rd);
            }
            self.get(rs1);
            self.get(rs2);
            self.op(op::I64_MUL);
            return self.set(rd);
        }
        // Word operands are widened first, so 64-bit division never overflows
        // for them; the result is truncated and sign-extended at the end.
        let signed = f3 & 1 == 0;
        for (r, to) in [(rs1, VA), (rs2, TMP)] {
            self.get(r);
            if word {
                self.ops(&[op::I32_WRAP, if signed { op::I64_EXTEND_I32_S } else { op::I64_EXTEND_I32_U }]);
            }
            self.local_set(to);
        }
        let remainder = f3 >= 6;
        self.local_get(TMP);
        self.op(op::I64_EQZ);
        self.open(op::IF, I64);
        if remainder {
            self.local_get(VA);
        } else {
            self.i64(u64::MAX);
        }
        self.op(op::ELSE);
        if signed {
            self.local_get(TMP);
            self.i64(u64::MAX);
            self.op(op::I64_EQ);
            self.open(op::IF, I64);
            self.i64(0);
            if !remainder {
                self.local_get(VA);
                self.op(op::I64_SUB);
            }
            self.op(op::ELSE);
        }
        self.local_get(VA);
        self.local_get(TMP);
        self.op([op::I64_DIV_S, op::I64_DIV_U, op::I64_REM_S, op::I64_REM_U][f3 as usize - 4]);
        if signed {
            self.end();
        }
        self.end();
        if word {
            self.op(op::I32_WRAP);
            self.set32(rd);
        } else {
            self.set(rd);
        }
    }

    /// Compute `rs1 + imm` into VA and push whether its page is in the
    /// direct map at `table`, for an aligned access of `1 << log2` bytes.
    fn probe(&mut self, rs1: usize, imm: u64, log2: u32, table: u32) {
        self.get(rs1);
        if imm != 0 {
            self.i64(imm);
            self.op(op::I64_ADD);
        }
        self.local_tee(VA);
        // slot index * size_of::<Direct>()
        const { assert!(size_of::<Direct>() == 16 && DirectMap::SLOTS == 256) };
        self.op(op::I32_WRAP);
        self.i32(8);
        self.op(op::I32_SHR_U);
        self.i32(0xff0);
        self.op(op::I32_AND);
        self.local_tee(ENTRY);
        self.mem(op::I64_LOAD, table + offset_of!(Direct, page) as u32);
        self.local_get(VA);
        self.i64(!0xfff | ((1 << log2) - 1));
        self.op(op::I64_AND);
        self.op(op::I64_EQ);
    }

    /// Push the host address for VA, after a successful probe.
    fn host_address(&mut self, table: u32) {
        self.local_get(VA);
        self.op(op::I32_WRAP);
        self.local_get(ENTRY);
        self.mem(op::I32_LOAD, table + offset_of!(Direct, offset) as u32);
        self.op(op::I32_ADD);
    }

    fn load(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rd, rs1, f3) = ((inst >> 7) as usize & 31, (inst >> 15) as usize & 31, (inst >> 12) & 7);
        let table = self.layout.loads;
        self.probe(rs1, imm_i(inst), f3 & 3, table);
        self.open(op::IF, I64);
        self.host_address(table);
        // lb lh lw ld lbu lhu lwu; wasm: 8_s 30, 8_u 31, 16_s 32, 16_u 33, 32_s 34, 32_u 35
        self.mem([op::I64_LOAD8_S, 0x32, 0x34, op::I64_LOAD, 0x31, 0x33, 0x35][f3 as usize], 0);
        self.op(op::ELSE);
        self.local_get(CPU);
        self.local_get(VA);
        self.i32(f3 as i32);
        self.call(self.layout.load, TYPE_LOAD);
        self.local_set(TMP);
        self.check(done, pc, next, |g| {
            if rd != 0 {
                g.local_get(TMP);
                g.set(rd);
            }
        });
        self.local_get(TMP);
        self.end();
        if rd != 0 {
            self.set(rd);
        } else {
            self.op(0x1a); // drop
        }
    }

    fn store(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rs1, rs2, f3) = ((inst >> 15) as usize & 31, (inst >> 20) as usize & 31, (inst >> 12) & 7);
        let table = self.layout.stores;
        self.probe(rs1, imm_s(inst), f3, table);
        self.open(op::IF, VOID);
        self.host_address(table);
        self.get(rs2);
        self.mem([0x3c, 0x3d, 0x3e, op::I64_STORE][f3 as usize], 0); // store8, 16, 32, 64
        self.op(op::ELSE);
        self.local_get(CPU);
        self.local_get(VA);
        self.get(rs2);
        self.i32(f3 as i32);
        self.call(self.layout.store, TYPE_STORE);
        self.check(done, pc, next, |_| {});
        self.end();
    }

    /// Run one instruction in the interpreter, passing registers in memory.
    fn interpret(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rd, rs1, rs2) = ((inst >> 7) as usize & 31, (inst >> 15) as usize & 31, (inst >> 20) as usize & 31);
        for r in [rs1, rs2] {
            if r != 0 {
                self.local_get(CPU);
                self.get(r);
                self.mem(op::I64_STORE, Self::reg_offset(r));
            }
        }
        self.local_get(CPU);
        self.i32(inst as i32);
        self.call(self.layout.exec, TYPE_EXEC);
        // Which instructions write an integer register: atomics, products,
        // and OP-FP comparisons, conversions to int, moves and FCLASS.
        let writes_rd = match inst & 0x7f {
            0x2f | 0x33 => true,
            0x53 => matches!(inst >> 27, 0x14 | 0x18 | 0x1c),
            _ => false,
        };
        let reload = |g: &mut Self| {
            if writes_rd && rd != 0 {
                g.local_get(CPU);
                g.mem(op::I64_LOAD, Self::reg_offset(rd));
                g.set(rd);
            }
        };
        self.check(done, pc, next, reload);
        reload(self);
    }

    // -- floating point: the common cases, when the FPU state is already dirty --

    fn freg_offset(r: usize) -> u32 {
        (offset_of!(Cpu, fregs) + 8 * r) as u32
    }

    /// Push whether `mstatus.FS` is dirty.
    fn fp_dirty(&mut self) {
        self.i32(0);
        self.mem(op::I32_LOAD, self.layout.mstatus);
        self.i32(csr::MSTATUS_FS as i32);
        self.op(op::I32_AND);
        self.i32(csr::MSTATUS_FS as i32);
        self.op(op::I32_EQ);
    }

    fn float_load(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rd, rs1, f3) = ((inst >> 7) as usize & 31, (inst >> 15) as usize & 31, (inst >> 12) & 7);
        let table = self.layout.loads;
        self.probe(rs1, imm_i(inst), f3, table);
        self.fp_dirty();
        self.op(op::I32_AND);
        self.open(op::IF, VOID);
        self.local_get(CPU);
        self.host_address(table);
        if f3 == 3 {
            self.mem(op::I64_LOAD, 0);
        } else {
            self.mem(0x35, 0); // load32_u, then NaN-box
            self.i64(0xffff_ffff << 32);
            self.op(op::I64_OR);
        }
        self.mem(op::I64_STORE, Self::freg_offset(rd));
        self.op(op::ELSE);
        self.interpret(inst, done, pc, next);
        self.end();
    }

    fn float_store(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rs1, rs2, f3) = ((inst >> 15) as usize & 31, (inst >> 20) as usize & 31, (inst >> 12) & 7);
        let table = self.layout.stores;
        self.probe(rs1, imm_s(inst), f3, table);
        self.fp_dirty();
        self.op(op::I32_AND);
        self.open(op::IF, VOID);
        self.host_address(table);
        self.local_get(CPU);
        self.mem(op::I64_LOAD, Self::freg_offset(rs2));
        self.mem(if f3 == 3 { op::I64_STORE } else { 0x3e }, 0);
        self.op(op::ELSE);
        self.interpret(inst, done, pc, next);
        self.end();
    }

    /// FADD.D, FSUB.D, FMUL.D, FDIV.D: wasm rounds to nearest-even, so its
    /// result is right under the same conditions as `fpu::fast_ok`.
    fn float_arithmetic(&mut self, inst: u32, done: usize, pc: u64, next: u64) {
        let (rd, rs1, rs2) = ((inst >> 7) as usize & 31, (inst >> 15) as usize & 31, (inst >> 20) as usize & 31);
        for r in [rs1, rs2] {
            self.local_get(CPU);
            self.mem(op::F64_LOAD, Self::freg_offset(r));
        }
        self.op(op::F64_ADD + (inst >> 27) as u8); // add, sub, mul, div are consecutive
        self.op(op::I64_REINTERPRET_F64);
        self.local_tee(TMP);
        // Exponent in 2..=2046: normal, finite, not near underflow.
        self.i64(52);
        self.op(op::I64_SHR_U);
        self.i64(0x7ff);
        self.op(op::I64_AND);
        self.i64(2);
        self.op(op::I64_SUB);
        self.i64(2045);
        self.op(op::I64_LT_U);
        self.fp_dirty();
        self.op(op::I32_AND);
        // Inexact already raised, and rounding to nearest-even: statically
        // (rm = 0), or dynamically with frm = 0.
        let mask = if (inst >> 12) & 7 == 7 { 0xe1 } else { 1 };
        self.i32(0);
        self.mem(op::I32_LOAD, self.layout.fcsr);
        self.i32(mask);
        self.op(op::I32_AND);
        self.i32(1);
        self.op(op::I32_EQ);
        self.op(op::I32_AND);
        self.open(op::IF, VOID);
        self.local_get(CPU);
        self.local_get(TMP);
        self.mem(op::I64_STORE, Self::freg_offset(rd));
        self.op(op::ELSE);
        self.interpret(inst, done, pc, next);
        self.end();
    }

    // -- the module --

    fn finish(mut self) -> Vec<u8> {
        let body = std::mem::take(&mut self.code);

        // Locals: BB and ENTRY; then PC, VA, TMP and the guest registers.
        self.ops(&[2, 2, I32]);
        leb(&mut self.code, 3 + self.used.len() as u64);
        self.op(I64);
        for r in self.used.clone() {
            self.local_get(CPU);
            self.mem(op::I64_LOAD, Self::reg_offset(r));
            self.local_set(self.locals[r]);
        }
        self.ops(&[op::BLOCK, VOID, op::LOOP, VOID]);
        for _ in 0..self.blocks {
            self.ops(&[op::BLOCK, VOID]);
        }
        self.local_get(BB);
        self.op(op::BR_TABLE);
        leb(&mut self.code, self.blocks as u64 - 1);
        for i in 0..self.blocks {
            leb(&mut self.code, i as u64);
        }
        self.op(op::END); // block 0 starts here
        self.code.extend(body); // closes the remaining blocks and the loop
        self.op(op::END); // $exit
        for r in 1..32 {
            if !self.written[r] {
                continue;
            }
            self.local_get(CPU);
            self.local_get(self.locals[r]);
            self.mem(op::I64_STORE, Self::reg_offset(r));
        }
        self.local_get(CPU);
        self.local_get(PC);
        self.mem(op::I64_STORE, offset_of!(Cpu, pc) as u32);
        self.local_get(BUDGET);
        self.op(op::END);
        module(&self.code)
    }
}

/// Wrap a function body into a module.
fn module(function: &[u8]) -> Vec<u8> {
    let mut m = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id: u8, content: &[u8]| {
        m.push(id);
        leb(&mut m, content.len() as u64);
        m.extend_from_slice(content);
    };
    // Types, in TYPE_* order.
    let types: [(&[u8], &[u8]); 4] =
        [(&[I32, I32], &[I32]), (&[I32, I64, I32], &[I64]), (&[I32, I64, I64, I32], &[]), (&[I32, I32], &[])];
    let mut t = vec![types.len() as u8];
    for (params, results) in types {
        t.push(0x60);
        for list in [params, results] {
            t.push(list.len() as u8);
            t.extend_from_slice(list);
        }
    }
    section(1, &t);
    // Imports: e.m, a memory, and e.t, a funcref table; no size requirements.
    section(2, &[2, 1, b'e', 1, b'm', 2, 0, 0, 1, b'e', 1, b't', 1, 0x70, 0, 0]);
    section(3, &[1, TYPE_REGION as u8]);
    section(7, &[1, 1, b'f', 0, 0]);
    let mut code = vec![1];
    leb(&mut code, function.len() as u64);
    code.extend_from_slice(function);
    section(10, &code);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(program: &[u32]) -> [u8; PAGE] {
        let mut p = [0u8; PAGE];
        for (i, inst) in program.iter().enumerate() {
            p[4 * i..4 * i + 4].copy_from_slice(&inst.to_le_bytes());
        }
        p
    }

    #[test]
    fn regions_follow_branches_and_stop_at_system_instructions() {
        // 0: beq a0,a1,+12  4: addi a0,a0,1  8: jal x0,-8  12: ecall
        let p = page(&[0x00b5_0663, 0x0015_0513, 0xff9f_f06f, 0x0000_0073]);
        let b = blocks(&p, 0);
        assert_eq!(b.iter().map(|b| (b.at, b.body.len())).collect::<Vec<_>>(), [(0, 1), (4, 2), (12, 0)]);
    }

    #[test]
    fn a_jump_into_the_middle_splits_a_block() {
        // 0: addi  4: addi  8: bne a0,a1,-4  (loops to 4)
        let p = page(&[0x0015_0513, 0x0015_0513, 0xfeb5_1ee3]);
        let b = blocks(&p, 0);
        assert_eq!((b[0].at, b[0].body.len(), b[0].end), (0, 1, 4));
        assert!(b.iter().any(|b| b.at == 4 && b.body.len() == 2));
    }

    #[test]
    fn an_instruction_crossing_the_page_is_left_out() {
        let mut p = page(&[]);
        p[PAGE - 2..].copy_from_slice(&0x0513u16.to_le_bytes()); // first half of an addi
        assert!(decode(&p, PAGE - 2).is_none());
        assert!(blocks(&p, PAGE - 2)[0].body.is_empty());
    }

    #[test]
    fn leb128() {
        let enc = |v| {
            let mut out = vec![];
            sleb(&mut out, v);
            out
        };
        assert_eq!(enc(-1), [0x7f]);
        assert_eq!(enc(64), [0xc0, 0x00]);
        assert_eq!(enc(-65), [0xbf, 0x7f]);
        assert_eq!(enc(i64::MIN).len(), 10);
    }
}
