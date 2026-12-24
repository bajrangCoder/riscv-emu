//! IEEE 754 arithmetic for the F and D extensions.
//!
//! Host floats can't be used directly: RISC-V has five rounding modes and
//! sticky exception flags, and NaN results must be canonical. So this is a
//! small soft-float core. Operands are unpacked to `m * 2^e` with an integer
//! significand, computed exactly (or with a sticky bit), and rounded once in
//! [`round_pack`].
//!
//! Arithmetic has a host-float fast path for the overwhelmingly common case;
//! see [`fast_ok`].

/// Exception flags, in `fflags` bit order.
pub const NX: u32 = 1; // inexact
pub const UF: u32 = 2; // underflow
pub const OF: u32 = 4; // overflow
pub const DZ: u32 = 8; // divide by zero
pub const NV: u32 = 16; // invalid

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Round {
    /// Nearest, ties to even
    Rne,
    /// Towards zero
    Rtz,
    /// Down (towards -inf)
    Rdn,
    /// Up (towards +inf)
    Rup,
    /// Nearest, ties away from zero
    Rmm,
}

impl Round {
    pub fn from_bits(rm: u32) -> Option<Round> {
        Some(match rm {
            0 => Round::Rne,
            1 => Round::Rtz,
            2 => Round::Rdn,
            3 => Round::Rup,
            4 => Round::Rmm,
            _ => return None,
        })
    }

    /// Round the magnitude up, given the kept LSB, the first dropped bit and the rest?
    fn up(self, sign: bool, odd: bool, guard: bool, sticky: bool) -> bool {
        match self {
            Round::Rne => guard && (sticky || odd),
            Round::Rtz => false,
            Round::Rdn => sign && (guard || sticky),
            Round::Rup => !sign && (guard || sticky),
            Round::Rmm => guard,
        }
    }
}

/// Binary interchange format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fmt {
    /// Fraction bits (without the implicit one).
    man: u32,
    /// Exponent bits.
    exp: u32,
}

pub const F32: Fmt = Fmt { man: 23, exp: 8 };
pub const F64: Fmt = Fmt { man: 52, exp: 11 };

impl Fmt {
    fn bias(self) -> i32 {
        (1 << (self.exp - 1)) - 1
    }
    fn sign_bit(self) -> u64 {
        1 << (self.man + self.exp)
    }
    fn man_mask(self) -> u64 {
        (1 << self.man) - 1
    }
    fn inf(self) -> u64 {
        ((1 << self.exp) - 1) << self.man
    }
    /// The canonical quiet NaN.
    pub fn nan(self) -> u64 {
        self.inf() | 1 << (self.man - 1)
    }
    fn signed(self, sign: bool, magnitude: u64) -> u64 {
        magnitude | if sign { self.sign_bit() } else { 0 }
    }
    pub fn is_nan(self, a: u64) -> bool {
        a & !self.sign_bit() > self.inf()
    }
    pub fn is_snan(self, a: u64) -> bool {
        self.is_nan(a) && a & 1 << (self.man - 1) == 0
    }
}

enum Num {
    Zero,
    Inf,
    Nan,
    /// `m * 2^e`, with m's top bit at position `man`.
    Finite {
        e: i32,
        m: u64,
    },
}

fn unpack(f: Fmt, a: u64) -> (bool, Num) {
    let sign = a & f.sign_bit() != 0;
    let exp = (a >> f.man) & ((1 << f.exp) - 1);
    let frac = a & f.man_mask();
    let num = if exp == (1 << f.exp) - 1 {
        if frac == 0 {
            Num::Inf
        } else {
            Num::Nan
        }
    } else if exp == 0 && frac == 0 {
        Num::Zero
    } else {
        let lsb = exp.max(1) as i32 - f.bias() - f.man as i32;
        let m = if exp == 0 { frac } else { frac | 1 << f.man };
        let shift = m.leading_zeros() - (63 - f.man); // normalise subnormals
        Num::Finite { e: lsb - shift as i32, m: m << shift }
    };
    (sign, num)
}

/// Round `sig * 2^e` (plus a nonzero tail below it if `sticky`) to `f`.
/// With `sticky`, `sig` must carry at least two bits beyond the precision.
fn round_pack(f: Fmt, sign: bool, e: i32, sig: u128, sticky: bool, rm: Round, flags: &mut u32) -> u64 {
    if sig == 0 {
        return f.signed(sign, 0);
    }
    let man = f.man as i32;
    let emin = 1 - f.bias();
    let top = e + 127 - sig.leading_zeros() as i32; // exponent of the leading bit

    // Keep the bits from 2^lsb up.
    let round_at = |lsb: i32| -> (u64, bool) {
        let shift = lsb - e;
        if shift <= 0 {
            return ((sig << -shift) as u64, sticky);
        }
        let (q, guard, rest) = if shift > 128 {
            (0, false, true)
        } else if shift == 128 {
            (0, sig >> 127 != 0, sig << 1 != 0)
        } else {
            let low = sig & ((1 << shift) - 1);
            ((sig >> shift) as u64, low >> (shift - 1) != 0, low & ((1 << (shift - 1)) - 1) != 0)
        };
        let rest = rest || sticky;
        (q + rm.up(sign, q & 1 == 1, guard, rest) as u64, guard || rest)
    };

    let lsb = top.max(emin) - man;
    let (mut q, inexact) = round_at(lsb);
    let mut exp = lsb + man;
    if q >> (man + 1) != 0 {
        q >>= 1;
        exp += 1;
    }
    if inexact {
        *flags |= NX;
        // RISC-V detects tininess after rounding: a value just below the
        // smallest normal that rounds up to it at full precision isn't tiny.
        if top < emin {
            let reaches_normal = top == emin - 1 && round_at(top - man).0 >> (man + 1) != 0;
            if !reaches_normal {
                *flags |= UF;
            }
        }
    }
    if exp > f.bias() {
        *flags |= OF | NX;
        let to_inf = match rm {
            Round::Rne | Round::Rmm => true,
            Round::Rtz => false,
            Round::Rdn => sign,
            Round::Rup => !sign,
        };
        return f.signed(sign, if to_inf { f.inf() } else { f.inf() - 1 });
    }
    let biased = if q >> man == 0 { 0 } else { (exp + f.bias()) as u64 };
    f.signed(sign, biased << man | q & f.man_mask())
}

fn propagate_nan(f: Fmt, ops: &[u64], flags: &mut u32) -> u64 {
    if ops.iter().any(|&a| f.is_snan(a)) {
        *flags |= NV;
    }
    f.nan()
}

fn invalid(f: Fmt, flags: &mut u32) -> u64 {
    *flags |= NV;
    f.nan()
}

/// Exact sum of two nonzero values `(sign, e, sig)`, rounded once.
fn add_exact(f: Fmt, a: (bool, i32, u128), b: (bool, i32, u128), rm: Round, flags: &mut u32) -> u64 {
    // Put both leading bits at bit 125, leaving room for a carry.
    let norm = |(s, e, m): (bool, i32, u128)| {
        let shift = m.leading_zeros() as i32 - 2;
        (s, e - shift, m << shift)
    };
    let (mut x, mut y) = (norm(a), norm(b));
    if (y.1, y.2) > (x.1, x.2) {
        std::mem::swap(&mut x, &mut y);
    }
    let d = (x.1 - y.1) as u32;
    let (ym, sticky) = if d >= 128 { (0, true) } else { (y.2 >> d, y.2 & ((1u128 << d) - 1) != 0) };
    let sum = if x.0 == y.0 {
        x.2 + ym
    } else {
        x.2 - ym - sticky as u128 // the lost tail borrows one unit; sticky covers the rest
    };
    if sum == 0 {
        return f.signed(rm == Round::Rdn, 0); // exact cancellation
    }
    round_pack(f, x.0, x.1, sum, sticky, rm, flags)
}

// ---- host fast path ----------------------------------------------------------------

/// Whether a host result can be used as is. With round-to-nearest-even and
/// the inexact flag already set (true after almost any FP code has run), a
/// normal, finite result can't change any flag. Anything near underflow or
/// overflow, and any special value, takes the soft path.
fn fast_ok(f: Fmt, r: u64, rm: Round, sticky_flags: u32) -> bool {
    let exp = (r >> f.man) & ((1 << f.exp) - 1);
    rm == Round::Rne && sticky_flags & NX != 0 && exp > 1 && exp < (1 << f.exp) - 1
}

macro_rules! host {
    ($f:expr, $a:expr, $b:expr, $op:tt) => {
        if $f == F64 {
            (f64::from_bits($a) $op f64::from_bits($b)).to_bits()
        } else {
            (f32::from_bits($a as u32) $op f32::from_bits($b as u32)).to_bits() as u64
        }
    };
}

// ---- arithmetic ---------------------------------------------------------------------

/// `flags` holds the already accumulated fflags on entry; new ones are OR-ed in.
pub fn add(f: Fmt, a: u64, b: u64, rm: Round, flags: &mut u32) -> u64 {
    let r = host!(f, a, b, +);
    if fast_ok(f, r, rm, *flags) {
        return r;
    }
    let ((sa, na), (sb, nb)) = (unpack(f, a), unpack(f, b));
    match (na, nb) {
        (Num::Nan, _) | (_, Num::Nan) => propagate_nan(f, &[a, b], flags),
        (Num::Inf, Num::Inf) if sa != sb => invalid(f, flags),
        (Num::Inf, _) => a,
        (_, Num::Inf) => b,
        (Num::Zero, Num::Zero) => f.signed(if sa == sb { sa } else { rm == Round::Rdn }, 0),
        (Num::Zero, _) => b,
        (_, Num::Zero) => a,
        (Num::Finite { e: ea, m: ma }, Num::Finite { e: eb, m: mb }) => {
            add_exact(f, (sa, ea, ma as u128), (sb, eb, mb as u128), rm, flags)
        }
    }
}

pub fn sub(f: Fmt, a: u64, b: u64, rm: Round, flags: &mut u32) -> u64 {
    if f.is_nan(b) {
        return propagate_nan(f, &[a, b], flags);
    }
    add(f, a, b ^ f.sign_bit(), rm, flags)
}

pub fn mul(f: Fmt, a: u64, b: u64, rm: Round, flags: &mut u32) -> u64 {
    let r = host!(f, a, b, *);
    if fast_ok(f, r, rm, *flags) {
        return r;
    }
    let ((sa, na), (sb, nb)) = (unpack(f, a), unpack(f, b));
    let sign = sa != sb;
    match (na, nb) {
        (Num::Nan, _) | (_, Num::Nan) => propagate_nan(f, &[a, b], flags),
        (Num::Inf, Num::Zero) | (Num::Zero, Num::Inf) => invalid(f, flags),
        (Num::Inf, _) | (_, Num::Inf) => f.signed(sign, f.inf()),
        (Num::Zero, _) | (_, Num::Zero) => f.signed(sign, 0),
        (Num::Finite { e: ea, m: ma }, Num::Finite { e: eb, m: mb }) => {
            round_pack(f, sign, ea + eb, ma as u128 * mb as u128, false, rm, flags)
        }
    }
}

pub fn div(f: Fmt, a: u64, b: u64, rm: Round, flags: &mut u32) -> u64 {
    let r = host!(f, a, b, /);
    if fast_ok(f, r, rm, *flags) {
        return r;
    }
    let ((sa, na), (sb, nb)) = (unpack(f, a), unpack(f, b));
    let sign = sa != sb;
    match (na, nb) {
        (Num::Nan, _) | (_, Num::Nan) => propagate_nan(f, &[a, b], flags),
        (Num::Inf, Num::Inf) | (Num::Zero, Num::Zero) => invalid(f, flags),
        (Num::Inf, _) => f.signed(sign, f.inf()),
        (_, Num::Inf) | (Num::Zero, _) => f.signed(sign, 0),
        (_, Num::Zero) => {
            *flags |= DZ;
            f.signed(sign, f.inf())
        }
        (Num::Finite { e: ea, m: ma }, Num::Finite { e: eb, m: mb }) => {
            let n = (ma as u128) << 66;
            let (q, rem) = (n / mb as u128, n % mb as u128);
            round_pack(f, sign, ea - eb - 66, q, rem != 0, rm, flags)
        }
    }
}

pub fn sqrt(f: Fmt, a: u64, rm: Round, flags: &mut u32) -> u64 {
    let (sign, n) = unpack(f, a);
    match n {
        Num::Nan => propagate_nan(f, &[a], flags),
        Num::Zero => a,
        _ if sign => invalid(f, flags),
        Num::Inf => a,
        Num::Finite { e, m } => {
            let r = if f == F64 {
                f64::from_bits(a).sqrt().to_bits()
            } else {
                f32::from_bits(a as u32).sqrt().to_bits() as u64
            };
            if fast_ok(f, r, rm, *flags) {
                return r;
            }
            // Scale so the exponent is even and the root has at least 60 bits.
            let shift = 72 - (e & 1);
            let n = (m as u128) << shift;
            let root = n.isqrt();
            round_pack(f, false, (e - shift) / 2, root, root * root != n, rm, flags)
        }
    }
}

/// Fused `a * b + c`, rounded once.
pub fn fma(f: Fmt, a: u64, b: u64, c: u64, rm: Round, flags: &mut u32) -> u64 {
    let ((sa, na), (sb, nb), (sc, nc)) = (unpack(f, a), unpack(f, b), unpack(f, c));
    let sp = sa != sb;
    // inf * 0 is invalid even when c is a quiet NaN.
    if matches!((&na, &nb), (Num::Inf, Num::Zero) | (Num::Zero, Num::Inf)) {
        return invalid(f, flags);
    }
    match (na, nb, nc) {
        (Num::Nan, _, _) | (_, Num::Nan, _) | (_, _, Num::Nan) => propagate_nan(f, &[a, b, c], flags),
        (Num::Inf, _, Num::Inf) | (_, Num::Inf, Num::Inf) if sp != sc => invalid(f, flags),
        (Num::Inf, _, _) | (_, Num::Inf, _) => f.signed(sp, f.inf()),
        (_, _, Num::Inf) => c,
        (Num::Zero, _, Num::Zero) | (_, Num::Zero, Num::Zero) => {
            f.signed(if sp == sc { sp } else { rm == Round::Rdn }, 0)
        }
        (Num::Zero, _, _) | (_, Num::Zero, _) => c,
        (Num::Finite { e: ea, m: ma }, Num::Finite { e: eb, m: mb }, nc) => {
            let product = (sp, ea + eb, ma as u128 * mb as u128);
            match nc {
                Num::Finite { e, m } => add_exact(f, product, (sc, e, m as u128), rm, flags),
                _ => round_pack(f, sp, product.1, product.2, false, rm, flags),
            }
        }
    }
}

// ---- comparisons ----------------------------------------------------------------------

/// Order-preserving integer key (both zeros map to 0).
fn key(f: Fmt, a: u64) -> i64 {
    let magnitude = (a & !f.sign_bit()) as i64;
    if a & f.sign_bit() != 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// FEQ: quiet, only signalling NaNs are invalid.
pub fn eq(f: Fmt, a: u64, b: u64, flags: &mut u32) -> bool {
    if f.is_nan(a) || f.is_nan(b) {
        propagate_nan(f, &[a, b], flags);
        return false;
    }
    key(f, a) == key(f, b)
}

/// FLT / FLE: any NaN is invalid.
pub fn less(f: Fmt, a: u64, b: u64, or_equal: bool, flags: &mut u32) -> bool {
    if f.is_nan(a) || f.is_nan(b) {
        *flags |= NV;
        return false;
    }
    let (a, b) = (key(f, a), key(f, b));
    a < b || (or_equal && a == b)
}

/// FMIN / FMAX (IEEE 754-2019 minimumNumber/maximumNumber): a NaN operand
/// loses to a number, and -0 < +0.
pub fn min_max(f: Fmt, a: u64, b: u64, max: bool, flags: &mut u32) -> u64 {
    if f.is_snan(a) || f.is_snan(b) {
        *flags |= NV;
    }
    match (f.is_nan(a), f.is_nan(b)) {
        (true, true) => f.nan(),
        (true, false) => b,
        (false, true) => a,
        _ => {
            let (ka, kb) = (key(f, a), key(f, b));
            let a_less = ka < kb || (ka == kb && a & f.sign_bit() != 0);
            if a_less != max {
                a
            } else {
                b
            }
        }
    }
}

pub fn classify(f: Fmt, a: u64) -> u64 {
    let sign = a & f.sign_bit() != 0;
    let magnitude = a & !f.sign_bit();
    let bit = if f.is_nan(a) {
        if f.is_snan(a) {
            8
        } else {
            9
        }
    } else {
        // 0..=3 for negative (inf, normal, subnormal, zero), mirrored to 7..=4.
        let kind = if magnitude == f.inf() {
            0
        } else if magnitude > f.man_mask() {
            1
        } else if magnitude != 0 {
            2
        } else {
            3
        };
        if sign {
            kind
        } else {
            7 - kind
        }
    };
    1 << bit
}

// ---- conversions ------------------------------------------------------------------------

pub fn convert(from: Fmt, to: Fmt, a: u64, rm: Round, flags: &mut u32) -> u64 {
    let (sign, n) = unpack(from, a);
    match n {
        Num::Nan => {
            propagate_nan(from, &[a], flags);
            to.nan()
        }
        Num::Inf => to.signed(sign, to.inf()),
        Num::Zero => to.signed(sign, 0),
        Num::Finite { e, m } => round_pack(to, sign, e, m as u128, false, rm, flags),
    }
}

/// Integer (given as sign and magnitude) to float.
pub fn from_int(f: Fmt, negative: bool, magnitude: u64, rm: Round, flags: &mut u32) -> u64 {
    round_pack(f, negative, 0, magnitude as u128, false, rm, flags)
}

/// Float to integer of `bits` width, saturating. The result is sign-extended
/// from `bits` to 64, as FCVT.W[U].x requires.
pub fn to_int(f: Fmt, a: u64, bits: u32, signed: bool, rm: Round, flags: &mut u32) -> u64 {
    let (max, min) =
        if signed { ((1i128 << (bits - 1)) - 1, -(1i128 << (bits - 1))) } else { ((1i128 << bits) - 1, 0) };
    let (sign, n) = unpack(f, a);
    let (value, inexact) = match n {
        Num::Nan => (i128::MAX, false),
        Num::Inf => (if sign { i128::MIN } else { i128::MAX }, false),
        Num::Zero => (0, false),
        Num::Finite { e, m } => {
            let (q, inexact) = if e >= 0 {
                // Anything this large is out of range anyway; cap the shift.
                ((m as u128) << e.min(70), false)
            } else {
                let shift = (-e).min(100) as u32;
                let m = m as u128;
                let guard = (m >> (shift - 1)) & 1 != 0;
                let rest = m & ((1 << (shift - 1)) - 1) != 0;
                let q = m >> shift;
                (q + rm.up(sign, q & 1 == 1, guard, rest) as u128, guard || rest)
            };
            (if sign { -(q as i128) } else { q as i128 }, inexact)
        }
    };
    let clamped = value.clamp(min, max);
    if clamped != value {
        *flags |= NV;
    } else if inexact {
        *flags |= NX;
    }
    if bits == 32 {
        clamped as i32 as i64 as u64
    } else {
        clamped as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: fn(f64) -> u64 = f64::to_bits;

    /// xorshift: deterministic pseudo-random bit patterns.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        /// Mostly raw patterns, often with nearby exponents or special values.
        fn f64(&mut self) -> u64 {
            let r = self.next();
            match r % 8 {
                0 => {
                    [0, 1 << 63, F64.inf(), F64.nan(), 1, F64.man_mask(), 1 << 52, F64.inf() - 1][(r >> 8) as usize % 8]
                }
                1..=4 => (self.next() & (F64.sign_bit() | F64.man_mask())) | (1000 + (r >> 8) % 50) << 52,
                _ => self.next(),
            }
        }
        fn f32(&mut self) -> u64 {
            let r = self.next();
            match r % 8 {
                0 => {
                    [0, 1 << 31, F32.inf(), F32.nan(), 1, F32.man_mask(), 1 << 23, F32.inf() - 1][(r >> 8) as usize % 8]
                }
                1..=4 => (self.next() & (F32.sign_bit() | F32.man_mask())) | (110 + (r >> 8) % 30) << 23,
                _ => self.next() & 0xffff_ffff,
            }
        }
    }

    fn same(f: Fmt, soft: u64, host: u64) -> bool {
        soft == host || (f.is_nan(soft) && f.is_nan(host))
    }

    /// The host rounds to nearest-even, so it is an oracle for RNE results.
    #[test]
    fn soft_path_matches_host_for_rne() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..300_000 {
            let (a, b, c) = (rng.f64(), rng.f64(), rng.f64());
            let (x, y, z) = (f64::from_bits(a), f64::from_bits(b), f64::from_bits(c));
            // flags start at 0, so the fast path is off.
            let rm = Round::Rne;
            assert!(same(F64, add(F64, a, b, rm, &mut 0), D(x + y)), "{x:e} + {y:e}");
            assert!(same(F64, sub(F64, a, b, rm, &mut 0), D(x - y)), "{x:e} - {y:e}");
            assert!(same(F64, mul(F64, a, b, rm, &mut 0), D(x * y)), "{x:e} * {y:e}");
            assert!(same(F64, div(F64, a, b, rm, &mut 0), D(x / y)), "{x:e} / {y:e}");
            assert!(same(F64, sqrt(F64, a, rm, &mut 0), D(x.sqrt())), "sqrt {x:e}");
            assert!(same(F64, fma(F64, a, b, c, rm, &mut 0), D(x.mul_add(y, z))), "{x:e} * {y:e} + {z:e}");
            assert!(same(F32, convert(F64, F32, a, rm, &mut 0), (x as f32).to_bits() as u64), "{x:e} as f32");

            let (a, b, c) = (rng.f32(), rng.f32(), rng.f32());
            let [x, y, z] = [a, b, c].map(|v| f32::from_bits(v as u32));
            let s = |v: f32| v.to_bits() as u64;
            assert!(same(F32, add(F32, a, b, rm, &mut 0), s(x + y)), "{x:e} + {y:e}");
            assert!(same(F32, mul(F32, a, b, rm, &mut 0), s(x * y)), "{x:e} * {y:e}");
            assert!(same(F32, div(F32, a, b, rm, &mut 0), s(x / y)), "{x:e} / {y:e}");
            assert!(same(F32, sqrt(F32, a, rm, &mut 0), s(x.sqrt())), "sqrt {x:e}");
            assert!(same(F32, fma(F32, a, b, c, rm, &mut 0), s(x.mul_add(y, z))), "{x:e} * {y:e} + {z:e}");
        }
    }

    /// Whenever the fast path is taken, the soft path agrees and adds no flag but NX.
    #[test]
    fn fast_path_agrees_with_soft_path() {
        let mut rng = Rng(42);
        for _ in 0..200_000 {
            let (a, b) = (rng.f64(), rng.f64());
            for op in [add, sub, mul, div] {
                let (mut slow, mut fast) = (0, NX);
                let r = op(F64, a, b, Round::Rne, &mut slow);
                assert_eq!(op(F64, a, b, Round::Rne, &mut fast), r);
                assert_eq!(fast, slow | NX);
            }
        }
    }

    #[test]
    fn directed_rounding_brackets_the_exact_value() {
        let (one, three) = (D(1.0), D(3.0));
        let r = |rm| div(F64, one, three, rm, &mut 0);
        assert_eq!(r(Round::Rup), r(Round::Rdn) + 1);
        assert_eq!(r(Round::Rtz), r(Round::Rdn));
        // Ties: 1 + 2^-53 is halfway between 1 and the next double.
        let half_ulp = D(2f64.powi(-53));
        assert_eq!(add(F64, one, half_ulp, Round::Rne, &mut 0), one);
        assert_eq!(add(F64, one, half_ulp, Round::Rmm, &mut 0), one + 1);
    }

    #[test]
    fn flags() {
        let run = |g: &dyn Fn(&mut u32) -> u64| {
            let mut flags = 0;
            g(&mut flags);
            flags
        };
        let max = D(f64::MAX);
        let tiny = 1u64; // smallest subnormal
        assert_eq!(run(&|f| div(F64, D(1.0), D(0.0), Round::Rne, f)), DZ);
        assert_eq!(run(&|f| div(F64, D(0.0), D(0.0), Round::Rne, f)), NV);
        assert_eq!(run(&|f| mul(F64, max, max, Round::Rne, f)), OF | NX);
        assert_eq!(run(&|f| mul(F64, tiny, D(0.5), Round::Rne, f)), UF | NX);
        assert_eq!(run(&|f| add(F64, tiny, tiny, Round::Rne, f)), 0, "exact subnormals don't underflow");
        assert_eq!(run(&|f| sqrt(F64, D(-1.0), Round::Rne, f)), NV);
        assert_eq!(run(&|f| add(F64, D(1.0), D(2.0), Round::Rne, f)), 0);
    }

    #[test]
    fn int_conversions_saturate() {
        let conv = |v: f64, bits, signed, rm| {
            let mut flags = 0;
            (to_int(F64, D(v), bits, signed, rm, &mut flags), flags)
        };
        assert_eq!(conv(-1.5, 32, true, Round::Rtz), (-1i64 as u64, NX));
        assert_eq!(conv(2.5, 32, true, Round::Rne), (2, NX));
        assert_eq!(conv(2.5, 32, true, Round::Rmm), (3, NX));
        assert_eq!(conv(3e9, 32, true, Round::Rtz), (i32::MAX as u64, NV));
        assert_eq!(conv(3e9, 32, false, Round::Rtz), (3_000_000_000u32 as i32 as i64 as u64, 0));
        assert_eq!(conv(-1.0, 64, false, Round::Rtz), (0, NV));
        assert_eq!(conv(-0.5, 64, false, Round::Rtz), (0, NX));
        assert_eq!(conv(f64::NAN, 64, true, Round::Rtz), (i64::MAX as u64, NV));
        assert_eq!(conv(1e300, 64, false, Round::Rtz), (u64::MAX, NV));
    }
}
