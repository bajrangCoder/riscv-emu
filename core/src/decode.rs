//! Instruction field helpers and the RV64C (compressed) expander.
//!
//! Compressed instructions are expanded into their 32-bit equivalents, so the
//! executor only has to understand one encoding.

// ---- 32-bit immediates -----------------------------------------------------

#[inline(always)]
pub fn imm_i(inst: u32) -> u64 {
    ((inst as i32) >> 20) as i64 as u64
}

#[inline(always)]
pub fn imm_s(inst: u32) -> u64 {
    ((((inst & 0xfe00_0000) as i32) >> 20) as i64 as u64) | ((inst >> 7) & 0x1f) as u64
}

#[inline(always)]
pub fn imm_b(inst: u32) -> u64 {
    ((((inst & 0x8000_0000) as i32) >> 19) as i64 as u64)
        | ((inst & 0x80) << 4) as u64
        | ((inst >> 20) & 0x7e0) as u64
        | ((inst >> 7) & 0x1e) as u64
}

#[inline(always)]
pub fn imm_u(inst: u32) -> u64 {
    (inst & 0xffff_f000) as i32 as i64 as u64
}

#[inline(always)]
pub fn imm_j(inst: u32) -> u64 {
    ((((inst & 0x8000_0000) as i32) >> 11) as i64 as u64)
        | (inst & 0xf_f000) as u64
        | ((inst >> 9) & 0x800) as u64
        | ((inst >> 20) & 0x7fe) as u64
}

// ---- encoders used by the compressed expander ------------------------------

const LOAD: u32 = 0x03;
const LOAD_FP: u32 = 0x07;
const OP_IMM: u32 = 0x13;
const OP_IMM_32: u32 = 0x1b;
const STORE: u32 = 0x23;
const STORE_FP: u32 = 0x27;
const OP: u32 = 0x33;
const LUI: u32 = 0x37;
const OP_32: u32 = 0x3b;
const BRANCH: u32 = 0x63;
const JALR: u32 = 0x67;
const JAL: u32 = 0x6f;
const EBREAK: u32 = 0x0010_0073;

fn r(f7: u32, rs2: u32, rs1: u32, f3: u32, rd: u32, op: u32) -> u32 {
    f7 << 25 | rs2 << 20 | rs1 << 15 | f3 << 12 | rd << 7 | op
}
fn i(imm: i32, rs1: u32, f3: u32, rd: u32, op: u32) -> u32 {
    ((imm as u32) & 0xfff) << 20 | rs1 << 15 | f3 << 12 | rd << 7 | op
}
fn s(imm: i32, rs2: u32, rs1: u32, f3: u32, op: u32) -> u32 {
    let imm = imm as u32;
    ((imm >> 5) & 0x7f) << 25 | rs2 << 20 | rs1 << 15 | f3 << 12 | (imm & 0x1f) << 7 | op
}
fn b(imm: i32, rs2: u32, rs1: u32, f3: u32) -> u32 {
    let imm = imm as u32;
    ((imm >> 12) & 1) << 31
        | ((imm >> 5) & 0x3f) << 25
        | rs2 << 20
        | rs1 << 15
        | f3 << 12
        | ((imm >> 1) & 0xf) << 8
        | ((imm >> 11) & 1) << 7
        | BRANCH
}
fn u(imm: i32, rd: u32, op: u32) -> u32 {
    (imm as u32 & 0xffff_f000) | rd << 7 | op
}
fn j(imm: i32, rd: u32) -> u32 {
    let imm = imm as u32;
    ((imm >> 20) & 1) << 31
        | ((imm >> 1) & 0x3ff) << 21
        | ((imm >> 11) & 1) << 20
        | ((imm >> 12) & 0xff) << 12
        | rd << 7
        | JAL
}

// ---- compressed field helpers ----------------------------------------------

#[inline(always)]
fn bits(c: u16, hi: u32, lo: u32) -> u32 {
    ((c as u32) >> lo) & ((1 << (hi - lo + 1)) - 1)
}
#[inline(always)]
fn bit(c: u16, n: u32) -> u32 {
    ((c as u32) >> n) & 1
}
#[inline(always)]
fn sext(v: u32, width: u32) -> i32 {
    ((v << (32 - width)) as i32) >> (32 - width)
}

/// Expand a 16-bit RV64C instruction into its 32-bit equivalent.
/// Returns `None` for illegal/reserved encodings.
pub fn expand_compressed(c: u16) -> Option<u32> {
    let f3 = bits(c, 15, 13);
    let rd = bits(c, 11, 7); // full register field (quadrants 1, 2)
    let rs2 = bits(c, 6, 2);
    let rdp = bits(c, 4, 2) + 8; // rd'/rs2' (x8..x15)
    let rs1p = bits(c, 9, 7) + 8; // rs1'/rd'
    let imm6 = sext(bit(c, 12) << 5 | bits(c, 6, 2), 6);
    let shamt = (bit(c, 12) << 5 | bits(c, 6, 2)) as i32;

    let inst = match (c & 3, f3) {
        // ---------------- quadrant 0 ----------------
        (0, 0) => {
            // C.ADDI4SPN
            let imm = bits(c, 10, 7) << 6 | bits(c, 12, 11) << 4 | bit(c, 5) << 3 | bit(c, 6) << 2;
            if imm == 0 {
                return None;
            }
            i(imm as i32, 2, 0, rdp, OP_IMM)
        }
        (0, 2) => {
            // C.LW
            let imm = bits(c, 12, 10) << 3 | bit(c, 6) << 2 | bit(c, 5) << 6;
            i(imm as i32, rs1p, 2, rdp, LOAD)
        }
        (0, 1) | (0, 3) => {
            // C.FLD / C.LD
            let imm = bits(c, 12, 10) << 3 | bits(c, 6, 5) << 6;
            i(imm as i32, rs1p, 3, rdp, if f3 == 1 { LOAD_FP } else { LOAD })
        }
        (0, 6) => {
            // C.SW
            let imm = bits(c, 12, 10) << 3 | bit(c, 6) << 2 | bit(c, 5) << 6;
            s(imm as i32, rdp, rs1p, 2, STORE)
        }
        (0, 5) | (0, 7) => {
            // C.FSD / C.SD
            let imm = bits(c, 12, 10) << 3 | bits(c, 6, 5) << 6;
            s(imm as i32, rdp, rs1p, 3, if f3 == 5 { STORE_FP } else { STORE })
        }

        // ---------------- quadrant 1 ----------------
        (1, 0) => i(imm6, rd, 0, rd, OP_IMM), // C.ADDI / C.NOP
        (1, 1) => {
            // C.ADDIW
            if rd == 0 {
                return None;
            }
            i(imm6, rd, 0, rd, OP_IMM_32)
        }
        (1, 2) => i(imm6, 0, 0, rd, OP_IMM), // C.LI
        (1, 3) if rd == 2 => {
            // C.ADDI16SP
            let imm = sext(
                bit(c, 12) << 9 | bit(c, 6) << 4 | bit(c, 5) << 6 | bits(c, 4, 3) << 7 | bit(c, 2) << 5,
                10,
            );
            if imm == 0 {
                return None;
            }
            i(imm, 2, 0, 2, OP_IMM)
        }
        (1, 3) => {
            // C.LUI
            let imm = sext(bit(c, 12) << 17 | bits(c, 6, 2) << 12, 18);
            if imm == 0 {
                return None;
            }
            u(imm, rd, LUI)
        }
        (1, 4) => {
            let rd = rs1p;
            match bits(c, 11, 10) {
                0 => i(shamt, rd, 5, rd, OP_IMM),           // C.SRLI
                1 => i(shamt | 0x400, rd, 5, rd, OP_IMM),   // C.SRAI
                2 => i(imm6, rd, 7, rd, OP_IMM),            // C.ANDI
                _ => match (bit(c, 12), bits(c, 6, 5)) {
                    (0, 0) => r(0x20, rdp, rd, 0, rd, OP),   // C.SUB
                    (0, 1) => r(0, rdp, rd, 4, rd, OP),      // C.XOR
                    (0, 2) => r(0, rdp, rd, 6, rd, OP),      // C.OR
                    (0, 3) => r(0, rdp, rd, 7, rd, OP),      // C.AND
                    (1, 0) => r(0x20, rdp, rd, 0, rd, OP_32), // C.SUBW
                    (1, 1) => r(0, rdp, rd, 0, rd, OP_32),   // C.ADDW
                    _ => return None,
                },
            }
        }
        (1, 5) => {
            // C.J
            let imm = sext(
                bit(c, 12) << 11
                    | bit(c, 11) << 4
                    | bits(c, 10, 9) << 8
                    | bit(c, 8) << 10
                    | bit(c, 7) << 6
                    | bit(c, 6) << 7
                    | bits(c, 5, 3) << 1
                    | bit(c, 2) << 5,
                12,
            );
            j(imm, 0)
        }
        (1, 6) | (1, 7) => {
            // C.BEQZ / C.BNEZ
            let imm = sext(
                bit(c, 12) << 8 | bits(c, 11, 10) << 3 | bits(c, 6, 5) << 6 | bits(c, 4, 3) << 1 | bit(c, 2) << 5,
                9,
            );
            b(imm, 0, rs1p, f3 - 6)
        }

        // ---------------- quadrant 2 ----------------
        (2, 0) => i(shamt, rd, 1, rd, OP_IMM), // C.SLLI
        (2, 2) => {
            // C.LWSP
            if rd == 0 {
                return None;
            }
            let imm = bit(c, 12) << 5 | bits(c, 6, 4) << 2 | bits(c, 3, 2) << 6;
            i(imm as i32, 2, 2, rd, LOAD)
        }
        (2, 1) | (2, 3) => {
            // C.FLDSP / C.LDSP (f0 is a real register, x0 isn't a valid target)
            if f3 == 3 && rd == 0 {
                return None;
            }
            let imm = bit(c, 12) << 5 | bits(c, 6, 5) << 3 | bits(c, 4, 2) << 6;
            i(imm as i32, 2, 3, rd, if f3 == 1 { LOAD_FP } else { LOAD })
        }
        (2, 4) => match (bit(c, 12), rd, rs2) {
            (0, 0, 0) => return None,
            (0, _, 0) => i(0, rd, 0, 0, JALR),    // C.JR
            (0, _, _) => r(0, rs2, 0, 0, rd, OP), // C.MV
            (1, 0, 0) => EBREAK,                  // C.EBREAK
            (1, _, 0) => i(0, rd, 0, 1, JALR),    // C.JALR
            _ => r(0, rs2, rd, 0, rd, OP),        // C.ADD
        },
        (2, 6) => {
            // C.SWSP
            let imm = bits(c, 12, 9) << 2 | bits(c, 8, 7) << 6;
            s(imm as i32, rs2, 2, 2, STORE)
        }
        (2, 5) | (2, 7) => {
            // C.FSDSP / C.SDSP
            let imm = bits(c, 12, 10) << 3 | bits(c, 9, 7) << 6;
            s(imm as i32, rs2, 2, 3, if f3 == 5 { STORE_FP } else { STORE })
        }
        _ => return None, // reserved
    };
    Some(inst)
}

/// Every 16-bit encoding expanded once (0 = illegal; no valid expansion is 0).
/// Decoding a compressed instruction is then a single table load.
pub fn compressed_table() -> &'static [u32; 65536] {
    static TABLE: std::sync::OnceLock<Box<[u32; 65536]>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = Box::new([0u32; 65536]);
        for (c, slot) in t.iter_mut().enumerate() {
            if c & 3 != 3 {
                *slot = expand_compressed(c as u16).unwrap_or(0);
            }
        }
        t
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_common_prologue_epilogue() {
        assert_eq!(expand_compressed(0x1141), Some(0xff01_0113)); // addi sp,sp,-16
        assert_eq!(expand_compressed(0xe406), Some(0x0011_3423)); // sd ra,8(sp)
        assert_eq!(expand_compressed(0x60a2), Some(0x0081_3083)); // ld ra,8(sp)
        assert_eq!(expand_compressed(0x0141), Some(0x0101_0113)); // addi sp,sp,16
        assert_eq!(expand_compressed(0x8082), Some(0x0000_8067)); // ret
    }

    #[test]
    fn expands_li_and_mv() {
        assert_eq!(expand_compressed(0x4505), Some(0x0010_0513)); // li a0,1
        assert_eq!(expand_compressed(0x8522), Some(0x0080_0533)); // mv a0,s0
    }

    #[test]
    fn table_matches_expander() {
        let t = compressed_table();
        for c in [0x1141u16, 0xe406, 0x60a2, 0x8082, 0x4505, 0x8522, 0x0000] {
            assert_eq!(t[c as usize], expand_compressed(c).unwrap_or(0));
        }
    }

    #[test]
    fn zero_is_illegal() {
        assert_eq!(expand_compressed(0x0000), None);
    }

    #[test]
    fn immediates_round_trip() {
        // beq x0,x0,-4  => imm_b == -4
        let inst = b(-4, 0, 0, 0);
        assert_eq!(imm_b(inst) as i64, -4);
        let inst = j(-2048, 0);
        assert_eq!(imm_j(inst) as i64, -2048);
        let inst = s(-1, 1, 2, 3, STORE);
        assert_eq!(imm_s(inst) as i64, -1);
    }
}
