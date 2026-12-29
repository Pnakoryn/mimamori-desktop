//! Go's `math.Pow` as it runs on amd64, bit for bit: the pure Go `pow` over the assembly
//! `Exp` (Shibata's method, with its FMA path) and `Log` of Go's `math` package (BSD
//! licence, The Go Authors). Rust's `powf` is correctly rounded more often and so differs
//! from Go in the last bit for about a third of the inputs, which shows in stored fuzzy
//! confidences (#51).
//!
//! Constants are written as Go's sources write them, and the names follow Go's.
#![allow(
    clippy::excessive_precision,
    clippy::approx_constant,
    clippy::many_single_char_names,
    clippy::neg_cmp_op_on_partial_ord,
    clippy::cast_precision_loss
)]

/// Go's `archExp` on amd64 with FMA (`exp_amd64.s`, the `avxfma` path).
#[allow(clippy::cast_possible_truncation)]
fn exp(x: f64) -> f64 {
    const LOG2E: f64 = 1.442_695_040_888_963_407_359_924_681_001_892;
    const LN2U: f64 = 0.693_147_180_559_662_956_511_601_805_686_950_683_593_75;
    const LN2L: f64 = 0.282_352_905_630_315_771_225_884_481_750_134_360_255_254_120_68e-12;
    const OVERFLOW: f64 = 7.097_827_128_933_84e2;
    const C: [f64; 7] = [
        2.480_158_730_158_730_158_7e-5,
        1.984_126_984_126_984_127e-4,
        1.388_888_888_888_888_888_9e-3,
        8.333_333_333_333_333_333_3e-3,
        4.166_666_666_666_666_666_7e-2,
        1.666_666_666_666_666_666_7e-1,
        0.5,
    ];
    if !x.is_finite() {
        return if x == f64::NEG_INFINITY { 0.0 } else { x };
    }
    if x > OVERFLOW {
        return f64::INFINITY;
    }
    // CVTSD2SL: round to nearest even; out of range gives i32::MIN.
    let t = (x * LOG2E).round_ties_even();
    let mut e: i32 = if t >= f64::from(i32::MIN) && t <= f64::from(i32::MAX) {
        t as i32
    } else {
        i32::MIN
    };
    let k = f64::from(e);
    let mut r = (-k).mul_add(LN2U, x);
    r = (-k).mul_add(LN2L, r);
    r *= 0.0625;
    let mut p = C[0];
    for c in &C[1..] {
        p = p.mul_add(r, *c);
    }
    p = p.mul_add(r, 1.0);
    let mut y = r * p;
    for _ in 0..3 {
        y *= y + 2.0;
    }
    y = (y + 2.0).mul_add(y, 1.0);
    // return y * 2**e
    let biased = i64::from(e) + 0x3FF;
    if biased <= 0 {
        if e < -52 - 0x3FF {
            return 0.0;
        }
        let bits = u64::try_from(biased + 0x3FE).unwrap_or(0) << 52;
        y *= f64::from_bits(bits);
        e = 1 - 0x3FF;
    } else if biased >= 0x7FF {
        return f64::INFINITY;
    }
    let bits = u64::try_from(i64::from(e) + 0x3FF).unwrap_or(0) << 52;
    y * f64::from_bits(bits)
}

/// Go's `archLog` on amd64 (`log_amd64.s`).
fn log(x: f64) -> f64 {
    const HSQRT2: f64 = 7.071_067_811_865_475_244_01e-1;
    const LN2HI: f64 = 6.931_471_803_691_238_164_90e-1;
    const LN2LO: f64 = 1.908_214_929_270_587_700_02e-10;
    const L1: f64 = 6.666_666_666_666_735_130e-1;
    const L2: f64 = 3.999_999_999_940_941_908e-1;
    const L3: f64 = 2.857_142_874_366_239_149e-1;
    const L4: f64 = 2.222_219_843_214_978_396e-1;
    const L5: f64 = 1.818_357_216_161_805_012e-1;
    const L6: f64 = 1.531_383_769_920_937_332e-1;
    const L7: f64 = 1.479_819_860_511_658_591e-1;
    let bits = x.to_bits();
    if bits & !(1 << 63) == 0 {
        return f64::NEG_INFINITY;
    }
    if x.is_sign_negative() {
        return f64::NAN;
    }
    if !x.is_finite() {
        return x;
    }
    let mut f1 = f64::from_bits((bits & 0x000F_FFFF_FFFF_FFFF) | 0x3FE0_0000_0000_0000);
    let ki = i32::try_from((bits >> 52) & 0x7FF).unwrap_or(0) - 0x3FE;
    let mut k = f64::from(ki);
    if !(HSQRT2 < f1) {
        k -= 1.0;
        f1 *= 2.0;
    }
    let f = f1 - 1.0;
    let s = f / (2.0 + f);
    let s2 = s * s;
    let s4 = s2 * s2;
    let t1 = s2 * (((L7 * s4 + L5) * s4 + L3) * s4 + L1);
    let t2 = s4 * ((L6 * s4 + L4) * s4 + L2);
    let r = t1 + t2;
    let hfsq = 0.5 * f * f;
    k * LN2HI - ((hfsq - (s * (hfsq + r) + k * LN2LO)) - f)
}

/// Go's `math.Frexp`: `x = frac * 2**exp` with `frac` in `[0.5, 1)`.
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn frexp(x: f64) -> (f64, i64) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let (mut x, mut e) = (x, 0i64);
    if x.abs() < f64::MIN_POSITIVE {
        x *= (1u64 << 52) as f64;
        e = -52;
    }
    let bits = x.to_bits();
    e += ((bits >> 52) & 0x7FF) as i64 - 1022;
    let frac = f64::from_bits((bits & !(0x7FF << 52)) | (1022 << 52));
    (frac, e)
}

/// Go's `math.Ldexp` for results in the normal range (the only ones `pow` makes here).
#[allow(clippy::cast_possible_truncation)]
fn ldexp(frac: f64, e: i64) -> f64 {
    let mut out = frac;
    let mut e = e;
    while e > 0 {
        let s = e.min(1000);
        out *= 2f64.powi(s as i32);
        e -= s;
    }
    while e < 0 {
        let s = (-e).min(1000);
        out /= 2f64.powi(s as i32);
        e += s;
    }
    out
}

/// Go's `math.Pow` on amd64.
#[must_use]
#[allow(clippy::float_cmp, clippy::cast_possible_truncation)]
pub fn pow(x: f64, y: f64) -> f64 {
    if y == 0.0 || x == 1.0 {
        return 1.0;
    }
    if y == 1.0 {
        return x;
    }
    if x.is_nan() || y.is_nan() || x <= 0.0 || x.is_infinite() || y.is_infinite() {
        // Edge cases Go handles specially; the scores here are never one of them.
        return x.powf(y);
    }
    if y == 0.5 {
        return x.sqrt();
    }
    if y == -0.5 {
        return 1.0 / x.sqrt();
    }
    let (mut yi, mut yf) = (y.abs().trunc(), y.abs().fract());
    if yi >= 9.223_372_036_854_775_808e18 {
        return x.powf(y);
    }
    let mut a1 = 1.0;
    let mut ae: i64 = 0;
    if yf != 0.0 {
        if yf > 0.5 {
            yf -= 1.0;
            yi += 1.0;
        }
        a1 = exp(yf * log(x));
    }
    let (mut x1, mut xe) = frexp(x);
    let mut i = yi as i64;
    while i != 0 {
        if !(-(1 << 12)..=(1 << 12)).contains(&xe) {
            ae += xe;
            break;
        }
        if i & 1 == 1 {
            a1 *= x1;
            ae += xe;
        }
        x1 *= x1;
        xe <<= 1;
        if x1 < 0.5 {
            x1 += x1;
            xe -= 1;
        }
        i >>= 1;
    }
    if y < 0.0 {
        a1 = 1.0 / a1;
        ae = -ae;
    }
    ldexp(a1, ae)
}

#[cfg(test)]
mod tests {
    use super::pow;

    #[test]
    #[allow(clippy::float_cmp)]
    fn matches_go() {
        // math.Float64bits(math.Pow(x, y)) as Go 1.27 printed it on amd64; the first and
        // the third differ from Rust's powf in the last bit.
        assert_eq!(pow(1.0 / 20000.0, 0.66).to_bits(), 0x3f57_c112_4bb2_1443);
        assert_eq!(pow(389.0 / 20000.0, 0.66).to_bits(), 0x3fb3_01f0_fc93_8448);
        assert_eq!(pow(6173.0 / 20000.0, 0.66).to_bits(), 0x3fdd_75ac_3b08_4382);
        assert_eq!(pow(0.25, 0.5), 0.5);
        assert_eq!(pow(2.0, 3.0), 8.0);
    }
}
