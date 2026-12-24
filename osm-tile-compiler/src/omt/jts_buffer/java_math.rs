//! Java's `Math` functions bit for bit, where the platform functions round
//! differently.

/// `Math.round` as a double.
#[inline]
pub(super) fn java_round(v: f64) -> f64 {
    let v = v + 0.5;
    // The floor, without calling it: the baseline x86-64 target has no
    // instruction for it. From 2^52 on every value is whole.
    if v.abs() < 4_503_599_627_370_496.0 {
        let truncated = v as i64 as f64;
        if truncated > v {
            truncated - 1.0
        } else {
            truncated
        }
    } else {
        v.floor()
    }
}

/// Double-double arithmetic: `(hi, lo)` with |lo| <= ulp(hi) / 2.
type Double = (f64, f64);

fn two_sum(a: f64, b: f64) -> Double {
    let s = a + b;
    let v = s - a;
    (s, (a - (s - v)) + (b - v))
}

fn add(a: Double, b: Double) -> Double {
    let (s, e) = two_sum(a.0, b.0);
    let (s, e) = two_sum(s, e + a.1 + b.1);
    (s, e)
}

fn mul(a: Double, b: Double) -> Double {
    let p = a.0 * b.0;
    let e = a.0.mul_add(b.0, -p);
    two_sum(p, e + a.0 * b.1 + a.1 * b.0)
}

/// Java's `Math.sin` and `Math.cos`, as nearly as can be had: HotSpot's
/// intrinsics round almost all results correctly, so this returns the
/// correctly rounded values, from a double-double evaluation (about 100 bits)
/// after reduction by pi/2. On 200,000 random angles they differ from JDK 21
/// in 0.14% of results, the platform functions in 0.21%. `(sin, cos)`; beyond
/// 1e6 radians, the platform functions.
pub(super) fn java_sin_cos(x: f64) -> (f64, f64) {
    if !x.is_finite() || x.abs() > 1.0e6 {
        return (x.sin(), x.cos());
    }
    // pi / 2 as the sum of three doubles.
    const P: [f64; 3] = [
        f64::from_bits(0x3FF9_21FB_5444_2D18),
        f64::from_bits(0x3C91_A626_3314_5C07),
        f64::from_bits(0xB91F_1976_B7ED_8FBC),
    ];
    let k = (x * std::f64::consts::FRAC_2_PI).round();
    let mut r = (x, 0.0);
    for part in P {
        let p = k * part;
        r = add(r, (-p, -(k.mul_add(part, -p))));
    }
    let (sin, cos) = short_series(r).unwrap_or_else(|| full_series(r));
    match (k as i64).rem_euclid(4) {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

/// The sine and cosine of `r`, |r| <= pi / 4 (plus rounding), rounded from
/// their Taylor series in double-double.
fn full_series(r: Double) -> (f64, f64) {
    let div = |a: Double, b: f64| {
        let q = a.0 / b;
        let r = add(a, (-(q * b), -(q.mul_add(b, -(q * b)))));
        two_sum(q, r.0 / b)
    };
    let r2 = mul(r, r);
    let (mut sin, mut term): (Double, Double) = (r, r);
    let mut n = 1.0;
    while term.0.abs() > 1.0e-40 {
        term = div(mul(term, r2), -((n + 1.0) * (n + 2.0)));
        sin = add(sin, term);
        n += 2.0;
    }
    let (mut cos, mut term): (Double, Double) = ((1.0, 0.0), (1.0, 0.0));
    let mut n = 0.0;
    while term.0.abs() > 1.0e-40 {
        term = div(mul(term, r2), -((n + 1.0) * (n + 2.0)));
        cos = add(cos, term);
        n += 2.0;
    }
    (sin.0 + sin.1, cos.0 + cos.1)
}

/// [`full_series`] with the small terms in plain doubles: the same values,
/// or `None` where the error of that could change how one of them rounds,
/// for one angle in some thousands.
fn short_series(r: Double) -> Option<(f64, f64)> {
    /// (-1)^(n / 2) / n! for n = 3, 5, 7 and n = 2, 4, 6.
    const SIN: [Double; 3] = [
        (-1.0 / 6.0, f64::from_bits(0xBC65_5555_5555_5555)),
        (1.0 / 120.0, f64::from_bits(0x3C01_1111_1111_1111)),
        (-1.0 / 5040.0, f64::from_bits(0xBB6A_01A0_1A01_A01A)),
    ];
    const COS: [Double; 3] = [
        (-0.5, 0.0),
        (1.0 / 24.0, f64::from_bits(0x3C45_5555_5555_5555)),
        (-1.0 / 720.0, f64::from_bits(0x3BEF_49F4_9F49_F49F)),
    ];
    let r2 = mul(r, r);
    /// The same for the seven terms from `n` on.
    const fn rest(mut n: u32) -> [f64; 7] {
        let mut terms = [1.0; 7];
        let mut at = 0;
        while at < terms.len() {
            let mut factor = n;
            while factor > 1 {
                // Exact up to 22!.
                terms[at] *= factor as f64;
                factor -= 1;
            }
            terms[at] = if n % 4 < 2 { 1.0 } else { -1.0 } / terms[at];
            at += 1;
            n += 2;
        }
        terms
    }
    const SIN_REST: [f64; 7] = rest(9);
    const COS_REST: [f64; 7] = rest(8);
    // The rest is below 2^-17 of the result, and so it is 2^-70 of it off.
    // The terms left out, from r^23 / 23! and r^22 / 22! on, are smaller.
    let series = |[a, b, c]: [Double; 3], rest: [f64; 7]| {
        let rest = rest.iter().rev().fold(0.0, |sum, term| sum * r2.0 + term);
        let sum = two_sum(c.0, rest * r2.0);
        let sum = add(b, mul((sum.0, sum.1 + c.1), r2));
        mul(add(a, mul(sum, r2)), r2)
    };
    let sin = series(SIN, SIN_REST);
    let sin = add(r, mul(sin, r));
    let cos = add((1.0, 0.0), series(COS, COS_REST));
    let rounded = |(hi, lo): Double| {
        let error = hi.abs() * f64::from_bits((1023 - 66) << 52);
        let value = hi + (lo - error);
        (value == hi + (lo + error)).then_some(value)
    };
    Some((rounded(sin)?, rounded(cos)?))
}

/// Java's `Math.atan2`, which is `StrictMath.atan2`: fdlibm's `e_atan2.c`,
/// bit for bit. The platform `atan2` rounds many results differently.
pub(super) fn java_atan2(y: f64, x: f64) -> f64 {
    const PI_O_4: f64 = f64::from_bits(0x3FE9_21FB_5444_2D18);
    const PI_O_2: f64 = f64::from_bits(0x3FF9_21FB_5444_2D18);
    const PI: f64 = f64::from_bits(0x4009_21FB_5444_2D18);
    const PI_LO: f64 = f64::from_bits(0x3CA1_A626_3314_5C07);
    const TINY: f64 = 1.0e-300;
    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    if x == 1.0 {
        return java_atan(y);
    }
    // 2 * sign(x) + sign(y)
    let m = usize::from(y.is_sign_negative()) | (usize::from(x.is_sign_negative()) << 1);
    if y == 0.0 {
        return match m {
            0 | 1 => y,
            2 => PI + TINY,
            _ => -PI - TINY,
        };
    }
    if x == 0.0 {
        return if y < 0.0 {
            -PI_O_2 - TINY
        } else {
            PI_O_2 + TINY
        };
    }
    if x.is_infinite() {
        return if y.is_infinite() {
            [
                PI_O_4 + TINY,
                -PI_O_4 - TINY,
                3.0 * PI_O_4 + TINY,
                -3.0 * PI_O_4 - TINY,
            ][m]
        } else {
            [0.0, -0.0, PI + TINY, -PI - TINY][m]
        };
    }
    if y.is_infinite() {
        return if y < 0.0 {
            -PI_O_2 - TINY
        } else {
            PI_O_2 + TINY
        };
    }
    let high = |v: f64| ((v.to_bits() >> 32) as i32) & 0x7fff_ffff;
    let k = (high(y) - high(x)) >> 20;
    let z = if k > 60 {
        PI_O_2 + 0.5 * PI_LO
    } else if x < 0.0 && k < -60 {
        0.0
    } else {
        java_atan((y / x).abs())
    };
    match m {
        0 => z,
        1 => -z,
        2 => PI - (z - PI_LO),
        _ => (z - PI_LO) - PI,
    }
}

/// fdlibm's `s_atan.c`, as `StrictMath.atan`.
fn java_atan(x: f64) -> f64 {
    const ATANHI: [f64; 4] = [
        f64::from_bits(0x3FDD_AC67_0561_BB4F),
        f64::from_bits(0x3FE9_21FB_5444_2D18),
        f64::from_bits(0x3FEF_730B_D281_F69B),
        f64::from_bits(0x3FF9_21FB_5444_2D18),
    ];
    const ATANLO: [f64; 4] = [
        f64::from_bits(0x3C7A_2B7F_222F_65E2),
        f64::from_bits(0x3C81_A626_3314_5C07),
        f64::from_bits(0x3C70_0788_7AF0_CBBD),
        f64::from_bits(0x3C91_A626_3314_5C07),
    ];
    const AT: [f64; 11] = [
        f64::from_bits(0x3FD5_5555_5555_550D),
        f64::from_bits(0xBFC9_9999_9998_EBC4),
        f64::from_bits(0x3FC2_4924_9200_83FF),
        f64::from_bits(0xBFBC_71C6_FE23_1671),
        f64::from_bits(0x3FB7_45CD_C54C_206E),
        f64::from_bits(0xBFB3_B0F2_AF74_9A6D),
        f64::from_bits(0x3FB1_0D66_A0D0_3D51),
        f64::from_bits(0xBFAD_DE2D_52DE_FD9A),
        f64::from_bits(0x3FA9_7B4B_2476_0DEB),
        f64::from_bits(0xBFA2_B444_2C6A_6C2F),
        f64::from_bits(0x3F90_AD3A_E322_DA11),
    ];
    let hx = (x.to_bits() >> 32) as i32;
    let ix = hx & 0x7fff_ffff;
    let mut x = x;
    let id;
    if ix >= 0x4410_0000 {
        // |x| >= 2^66
        if x.is_nan() {
            return x + x;
        }
        return if hx > 0 {
            ATANHI[3] + ATANLO[3]
        } else {
            -ATANHI[3] - ATANLO[3]
        };
    }
    if ix < 0x3fdc_0000 {
        // |x| < 0.4375
        if ix < 0x3e20_0000 {
            return x;
        }
        id = None;
    } else {
        x = x.abs();
        if ix < 0x3ff3_0000 {
            if ix < 0x3fe6_0000 {
                id = Some(0);
                x = (2.0 * x - 1.0) / (2.0 + x);
            } else {
                id = Some(1);
                x = (x - 1.0) / (x + 1.0);
            }
        } else if ix < 0x4003_8000 {
            id = Some(2);
            x = (x - 1.5) / (1.0 + 1.5 * x);
        } else {
            id = Some(3);
            x = -1.0 / x;
        }
    }
    let z = x * x;
    let w = z * z;
    let s1 = z * (AT[0] + w * (AT[2] + w * (AT[4] + w * (AT[6] + w * (AT[8] + w * AT[10])))));
    let s2 = w * (AT[1] + w * (AT[3] + w * (AT[5] + w * (AT[7] + w * AT[9]))));
    match id {
        None => x - x * (s1 + s2),
        Some(id) => {
            let z = ATANHI[id] - ((x * (s1 + s2) - ATANLO[id]) - x);
            if hx < 0 { -z } else { z }
        }
    }
}

/// Java's `Math.hypot`, which is `StrictMath.hypot`: the fdlibm algorithm of
/// JDK 21's `FdLibm.Hypot`, bit for bit. The platform `hypot` rounds some
/// results differently in the last bit.
pub(crate) fn java_hypot(x: f64, y: f64) -> f64 {
    // Integers this small leave no low words below: every operation up to
    // the square root is exact, whichever branch is taken.
    let small_integer = |v: f64| f64::from(v as i32) == v && v.abs() < 1_048_576.0;
    if small_integer(x) && small_integer(y) {
        return (x * x + y * y).sqrt();
    }
    any_hypot(x, y)
}

/// [`java_hypot`] by the steps of `FdLibm.Hypot`.
fn any_hypot(x: f64, y: f64) -> f64 {
    let (mut a, mut b) = (x.abs(), y.abs());
    if !a.is_finite() || !b.is_finite() {
        return if a == f64::INFINITY || b == f64::INFINITY {
            f64::INFINITY
        } else {
            a + b
        };
    }
    if b > a {
        std::mem::swap(&mut a, &mut b);
    }
    let high = |v: f64| (v.to_bits() >> 32) as i32;
    let with_high = |high: i32| f64::from_bits(u64::from(high as u32) << 32);
    let (mut ha, mut hb) = (high(a), high(b));
    if ha - hb > 0x3c0_0000 {
        return a + b;
    }
    let mut k = 0;
    if a > f64::from_bits(0x5f30_0000_ffff_ffff) {
        // Scale a and b by 2^-600.
        ha -= 0x2580_0000;
        hb -= 0x2580_0000;
        a *= f64::from_bits(0x1a7 << 52);
        b *= f64::from_bits(0x1a7 << 52);
        k += 600;
    }
    if b < f64::from_bits(0x20b << 52) {
        if b < f64::MIN_POSITIVE {
            if b == 0.0 {
                return a;
            }
            let t1 = f64::from_bits(0x7fd << 52);
            b *= t1;
            a *= t1;
            k -= 1022;
        } else {
            // Scale a and b by 2^600.
            ha += 0x2580_0000;
            hb += 0x2580_0000;
            a *= f64::from_bits(0x657 << 52);
            b *= f64::from_bits(0x657 << 52);
            k -= 600;
        }
    }
    let mut w = a - b;
    if w > b {
        let t1 = with_high(ha);
        let t2 = a - t1;
        w = (t1 * t1 - (b * (-b) - t2 * (a + t1))).sqrt();
    } else {
        a += a;
        let y1 = with_high(hb);
        let y2 = b - y1;
        let t1 = with_high(ha + 0x0010_0000);
        let t2 = a - t1;
        w = (t1 * y1 - (w * (-w) - (t1 * y2 + t2 * b))).sqrt();
    }
    if k != 0 {
        f64::from_bits(((1023 + k) as u64) << 52) * w
    } else {
        w
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn java_round_matches_the_floor() {
        for v in [
            0.0,
            -0.0,
            0.5,
            -0.5,
            0.49999999999999994,
            -0.3,
            -0.7,
            1.5,
            -1.5,
            2.5,
            -2.5,
            4160.4999,
            -64.5,
            1e9 + 0.5,
            4503599627370495.5,
            4503599627370497.0,
            -4503599627370497.0,
            1e300,
            -1e300,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let expected = (v + 0.5f64).floor();
            assert_eq!(super::java_round(v).to_bits(), expected.to_bits(), "{v}");
        }
        assert!(super::java_round(f64::NAN).is_nan());
    }
    #[test]
    fn math_matches_java_where_the_platform_rounds_differently() {
        // (x, y, Math.hypot) from JDK 21, where the platform hypot differs.
        for (x, y, expected) in [
            (0x409D20CE81BFD15C, 0x409773DDE188B804, 0x40A2B2B5D50B3B22),
            (0x3FE81F779F726A20, 0x3F129F6FE47E5DD3, 0x3FE81F77A13E784F),
            (0x40802B8000000000, 0xC0427C80F82A8AC9, 0x4080360DC8F4914F),
            (0xBFF35ECFA73DE2AE, 0x3F3010FD6EC58417, 0x3FF35ECFADE79AFD),
            (0x3FC5A6988E1CDB7C, 0xBF392EA4A6F1173C, 0x3FC5A69C37614E1B),
            (0x40AC48A000000000, 0x40945A95DD718AE6, 0x40AE0F138D897288),
        ] {
            let (x, y) = (f64::from_bits(x), f64::from_bits(y));
            assert_eq!(super::java_hypot(x, y).to_bits(), expected);
            // Scaling to MVT units keeps it exact.
            assert_eq!(
                super::java_hypot(16.0 * x, 16.0 * y),
                16.0 * f64::from_bits(expected)
            );
        }
        // (y, x, Math.atan2), where the platform atan2 differs.
        for (y, x, expected) in [
            (0x4038EABDE93DA016, 0xC02E568B0F784180, 0x4000F0F206C35424),
            (0x4039B351F9C76D06, 0xC02F99C1BF6AD158, 0x4000F9E44F0F2E2E),
            (0xC035105C59770668, 0xC03216475EA6D78F, 0xC0023E10445EB866),
            (0x40388FFDB9E56EA7, 0x4022C10C44C2155D, 0x3FF34C396C688064),
            (0xBFFCD8184ABED924, 0x403A3EE25B7242FF, 0xBFB18E7838A5EB30),
            (0x403CB71B23256F5A, 0xC046972B4D84BAB2, 0x40049A7DDF738BBA),
        ] {
            assert_eq!(
                super::java_atan2(f64::from_bits(y), f64::from_bits(x)).to_bits(),
                expected
            );
        }
        // (angle, Math.sin, Math.cos) of limited mitre joins in landuse tile
        // 9/286/174, where the platform sin is a unit in the last place off.
        for (angle, sin, cos) in [
            (
                0x40020F5A6F6B6867_u64,
                0x3FE8BF3804B54771_u64,
                0xBFE449A319F347EE_u64,
            ),
            (0x4006C7DDF98360A0, 0x3FD28BD2D0610673, 0xBFEEA07F75210D10),
            (0xC003BC88E8FE52C9, 0xBFE3FC2E9AEB7C8F, 0xBFE8FDEED1A23958),
        ] {
            let (s, c) = super::java_sin_cos(f64::from_bits(angle));
            assert_eq!((s.to_bits(), c.to_bits()), (sin, cos));
        }
    }

    #[test]
    fn the_short_series_rounds_like_the_full_one() {
        let mut state = 1u64;
        let mut random = || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut unsure = 0;
        let mut check = |r: super::Double| {
            let bits = |(sin, cos): (f64, f64)| (sin.to_bits(), cos.to_bits());
            match super::short_series(r) {
                Some(short) => assert_eq!(bits(short), bits(super::full_series(r)), "{r:?}"),
                None => unsure += 1,
            }
        };
        const COUNT: usize = 1_000_000;
        // The reduction by pi / 2 leaves a little more, by rounding.
        const LIMIT: f64 = std::f64::consts::FRAC_PI_4 * 1.000_001;
        for i in 0..COUNT {
            // Angles of every size, a third of them small.
            let size = if i % 3 == 0 {
                0.5f64.powi((i % 60) as i32)
            } else {
                1.0
            };
            let hi = (random() * 2.0 - 1.0) * size * LIMIT;
            check((hi, hi * (random() - 0.5) * f64::EPSILON / 2.0));
        }
        check((0.0, 0.0));
        assert!((1..COUNT / 500).contains(&unsure), "{unsure}");
    }

    #[test]
    fn hypot_of_small_integers_matches_the_general_steps() {
        let check = |x: i32, y: i32| {
            let (x, y) = (f64::from(x), f64::from(y));
            assert_eq!(
                super::java_hypot(x, y).to_bits(),
                super::any_hypot(x, y).to_bits(),
                "{x} {y}"
            );
        };
        for x in -300..=300 {
            for y in -300..=300 {
                check(x, y);
            }
        }
        let mut state = 1u64;
        for _ in 0..500_000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            // Of every size up to the limit.
            let of = |bits: u64, size: u64| (bits & ((1 << (size % 20 + 1)) - 1)) as i32;
            let (x, y) = (
                of(state >> 40, state >> 30),
                of(state >> 20 & 0xF_FFFF, state >> 35),
            );
            check(x, -y);
        }
        check(1_048_575, 1_048_575);
        check(1_048_575, 0);
    }
}
