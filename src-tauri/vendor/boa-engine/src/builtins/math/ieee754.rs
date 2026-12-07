//! GGS-patch: V8 12.4's `src/base/ieee754.cc` — the fdlibm implementations Node's
//! V8 actually ships — ported verbatim so every `Math.*` answer bit-for-bit what
//! Node answers (the stock Rust/UCRT answers differed in the last ulp on tan,
//! cbrt, sinh, cosh, tanh, atanh, acosh, ...). `Math.sin/cos/tan/asin/acos/atan/
//! exp/log/log2/log10/pow/atan2/cbrt/sinh/cosh/tanh/asinh/acosh/atanh` route
//! through these; `sqrt/hypot` stay on the hardware/Rust answers, which already
//! match. Reference: `target/studio/vendor-ref/ieee754_124.cc` (scratch, outside
//! the source tree).

#[inline]
fn get_high_word(x: f64) -> i32 {
    ((x.to_bits() >> 32) as u32) as i32
}

#[inline]
fn get_low_word(x: f64) -> u32 {
    x.to_bits() as u32
}

#[inline]
fn insert_words(hx: i32, lx: u32) -> f64 {
    f64::from_bits(((hx as u32 as u64) << 32) | lx as u64)
}

#[inline]
fn set_high_word(x: f64, hx: i32) -> f64 {
    f64::from_bits((x.to_bits() & 0x0000_0000_FFFF_FFFF) | ((hx as u32 as u64) << 32))
}

#[inline]
fn set_low_word(x: f64, lx: u32) -> f64 {
    f64::from_bits((x.to_bits() & 0xFFFF_FFFF_0000_0000) | lx as u64)
}

/// fdlibm `scalbn`: `x * 2^n` computed by exponent arithmetic, subnormals exact.
#[inline]
fn scalbn(x: f64, n: i32) -> f64 {
    let mut y = x;
    let mut n = n;
    if n > 1023 {
        y *= f64::from_bits(0x7FE0_0000_0000_0000); // 2^1023
        n -= 1023;
        if n > 1023 {
            y *= f64::from_bits(0x7FE0_0000_0000_0000);
            n -= 1023;
            if n > 1023 {
                n = 1023;
            }
        }
    } else if n < -1022 {
        // 2^-1022 * 2^53 to keep the result normal
        y *= f64::from_bits(0x0010_0000_0000_0000) * f64::from_bits(0x4340_0000_0000_0000);
        n += 1022 - 53;
        if n < -1022 {
            y *= f64::from_bits(0x0010_0000_0000_0000) * f64::from_bits(0x4340_0000_0000_0000);
            n += 1022 - 53;
            if n < -1022 {
                n = -1022;
            }
        }
    }
    y * f64::from_bits((((1023 + n) as u64) << 52))
}

/// `(2/pi)` as 24-bit chunks — 396 hex digits, the fdlibm table.
static TWO_OVER_PI: [i32; 66] = [
    0xA2F983, 0x6E4E44, 0x1529FC, 0x2757D1, 0xF534DD, 0xC0DB62, 0x95993C, 0x439041, 0xFE5163,
    0xABDEBB, 0xC561B7, 0x246E3A, 0x424DD2, 0xE00649, 0x2EEA09, 0xD1921C, 0xFE1DEB, 0x1CB129,
    0xA73EE8, 0x8235F5, 0x2EBB44, 0x84E99C, 0x7026B4, 0x5F7E41, 0x3991D6, 0x398353, 0x39F49C,
    0x845F8B, 0xBDF928, 0x3B1FF8, 0x97FFDE, 0x05980F, 0xEF2F11, 0x8B5A0A, 0x6D1F6D, 0x367ECF,
    0x27CB09, 0xB74F46, 0x3F669E, 0x5FEA2D, 0x7527BA, 0xC7EBE5, 0xF17B3D, 0x0739F7, 0x8A5292,
    0xEA6BFB, 0x5FB11F, 0x8D5D08, 0x560330, 0x46FC7B, 0x6BABF0, 0xCFBC20, 0x9AF436, 0x1DA9E3,
    0x91615E, 0xE61B08, 0x659985, 0x5F14A0, 0x68408D, 0xFFD880, 0x4D7327, 0x310606, 0x1556CA,
    0x73A8C9, 0x60E27B, 0xC08C6B,
];

static NPIO2_HW: [i32; 32] = [
    0x3FF921FB, 0x400921FB, 0x4012D97C, 0x401921FB, 0x401F6A7A, 0x4022D97C, 0x4025FDBB,
    0x402921FB, 0x402C463A, 0x402F6A7A, 0x4031475C, 0x4032D97C, 0x40346B9C, 0x4035FDBB,
    0x40378FDB, 0x403921FB, 0x403AB41B, 0x403C463A, 0x403DD85A, 0x403F6A7A, 0x40407E4C,
    0x4041475C, 0x4042106C, 0x4042D97C, 0x4043A28C, 0x40446B9C, 0x404534AC, 0x4045FDBB,
    0x4046C6CB, 0x40478FDB, 0x404858EB, 0x404921FB,
];

/// `rem_pio2(x)` → `(n, [y0, y1])`: `x ≈ n·π/2 + y0 + y1`, `|y0+y1| ≤ π/4`.
fn rem_pio2(x: f64, y: &mut [f64; 2]) -> i32 {
    const ZERO: f64 = 0.0;
    const HALF: f64 = 5.00000000000000000000e-01;
    const TWO24: f64 = 1.67772160000000000000e+07;
    const INVPIO2: f64 = 6.36619772367581382433e-01;
    const PIO2_1: f64 = 1.57079632673412561417e+00;
    const PIO2_1T: f64 = 6.07710050650619224932e-11;
    const PIO2_2: f64 = 6.07710050630396597660e-11;
    const PIO2_2T: f64 = 2.02226624879595063154e-21;
    const PIO2_3: f64 = 2.02226624871116645580e-21;
    const PIO2_3T: f64 = 8.47842766036889956997e-32;

    let mut tx = [0.0f64; 3];
    let mut z = 0.0f64;

    let hx = get_high_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ix <= 0x3FE9_21FB {
        y[0] = x;
        y[1] = 0.0;
        return 0;
    }
    if ix < 0x4002_D97C {
        if hx > 0 {
            let mut z = x - PIO2_1;
            if ix != 0x3FF9_21FB {
                y[0] = z - PIO2_1T;
                y[1] = (z - y[0]) - PIO2_1T;
            } else {
                z -= PIO2_2;
                y[0] = z - PIO2_2T;
                y[1] = (z - y[0]) - PIO2_2T;
            }
            return 1;
        } else {
            let mut z = x + PIO2_1;
            if ix != 0x3FF9_21FB {
                y[0] = z + PIO2_1T;
                y[1] = (z - y[0]) + PIO2_1T;
            } else {
                z += PIO2_2;
                y[0] = z + PIO2_2T;
                y[1] = (z - y[0]) + PIO2_2T;
            }
            return -1;
        }
    }
    if ix <= 0x4139_21FB {
        let mut t = x.abs();
        let n = (t * INVPIO2 + HALF) as i32;
        let fn_ = n as f64;
        let mut r = t - fn_ * PIO2_1;
        let mut w = fn_ * PIO2_1T;
        if n < 32 && ix != NPIO2_HW[(n - 1) as usize] {
            y[0] = r - w;
        } else {
            let j = ix >> 20;
            y[0] = r - w;
            let high = get_high_word(y[0]) as u32;
            let mut i = j - (((high >> 20) & 0x7FF) as i32);
            if i > 16 {
                t = r;
                w = fn_ * PIO2_2;
                r = t - w;
                w = fn_ * PIO2_2T - ((t - r) - w);
                y[0] = r - w;
                let high = get_high_word(y[0]) as u32;
                i = j - (((high >> 20) & 0x7FF) as i32);
                if i > 49 {
                    t = r;
                    w = fn_ * PIO2_3;
                    r = t - w;
                    w = fn_ * PIO2_3T - ((t - r) - w);
                    y[0] = r - w;
                }
            }
        }
        y[1] = (r - y[0]) - w;
        if hx < 0 {
            y[0] = -y[0];
            y[1] = -y[1];
            return -n;
        }
        return n;
    }
    if ix >= 0x7FF0_0000 {
        y[0] = x - x;
        y[1] = y[0];
        return 0;
    }
    // z = scalbn(|x|, ilogb(x) - 23)
    let low = get_low_word(x);
    z = set_low_word(z, low);
    let e0 = (ix >> 20) - 1046;
    z = set_high_word(z, ix.wrapping_sub(((e0 as u32) << 20) as i32));
    let mut i = 0;
    while i < 2 {
        tx[i] = z as i32 as f64;
        z = (z - tx[i]) * TWO24;
        i += 1;
    }
    tx[2] = z;
    let mut nx = 3usize;
    while tx[nx - 1] == ZERO {
        nx -= 1;
    }
    let n = kernel_rem_pio2(&mut tx, y, e0, nx as i32, 2, &TWO_OVER_PI);
    if hx < 0 {
        y[0] = -y[0];
        y[1] = -y[1];
        return -n;
    }
    n
}

fn kernel_rem_pio2(
    x: &mut [f64; 3],
    y: &mut [f64; 2],
    e0: i32,
    nx: i32,
    prec: i32,
    ipio2: &[i32; 66],
) -> i32 {
    static INIT_JK: [i32; 4] = [2, 3, 4, 6];
    static PIO2: [f64; 8] = [
        1.57079625129699707031e+00,
        7.54978941586159635335e-08,
        5.39030252995776476554e-15,
        3.28200341580791294123e-22,
        1.27065575308067607349e-29,
        1.22933308981111328932e-36,
        2.73370053816464559624e-44,
        2.16741683877804819444e-51,
    ];
    const ZERO: f64 = 0.0;
    const ONE: f64 = 1.0;
    const TWO24: f64 = 1.67772160000000000000e+07;
    const TWON24: f64 = 5.96046447753906250000e-08;

    let mut f = [0.0f64; 20];
    let mut fq = [0.0f64; 20];
    let mut q = [0.0f64; 20];
    let mut iq = [0i32; 20];

    let jk = INIT_JK[prec as usize];
    let jp = jk;
    let jx = nx - 1;
    let mut jv = (e0 - 3) / 24;
    if jv < 0 {
        jv = 0;
    }
    let mut q0 = e0 - 24 * (jv + 1);

    let mut j = jv - jx;
    let m = jx + jk;
    for i in 0..=m {
        f[i as usize] = if j < 0 { ZERO } else { ipio2[j as usize] as f64 };
        j += 1;
    }

    for i in 0..=jk {
        let mut fw = 0.0;
        for j in 0..=jx {
            fw += x[j as usize] * f[(jx + i - j) as usize];
        }
        q[i as usize] = fw;
    }

    let mut jz = jk;
    loop {
        // distill q[] into iq[] reversingly
        let mut z = q[jz as usize];
        let mut i = 0;
        let mut j = jz;
        while j > 0 {
            let fw = (TWON24 * z) as i32 as f64;
            iq[i as usize] = (z - TWO24 * fw) as i32;
            z = q[(j - 1) as usize] + fw;
            i += 1;
            j -= 1;
        }

        // compute n
        let mut z = scalbn(z, q0);
        z -= 8.0 * (z * 0.125).floor();
        let mut n = z as i32;
        z -= n as f64;
        let mut ih = 0i32;
        if q0 > 0 {
            let i = iq[(jz - 1) as usize] >> (24 - q0);
            n += i;
            iq[(jz - 1) as usize] -= i << (24 - q0);
            ih = iq[(jz - 1) as usize] >> (23 - q0);
        } else if q0 == 0 {
            ih = iq[(jz - 1) as usize] >> 23;
        } else if z >= 0.5 {
            ih = 2;
        }

        if ih > 0 {
            n += 1;
            let mut carry = 0i32;
            for i in 0..jz {
                let j = iq[i as usize];
                if carry == 0 {
                    if j != 0 {
                        carry = 1;
                        iq[i as usize] = 0x1000000 - j;
                    }
                } else {
                    iq[i as usize] = 0xFFFFFF - j;
                }
            }
            if q0 > 0 {
                match q0 {
                    1 => iq[(jz - 1) as usize] &= 0x7FFFFF,
                    2 => iq[(jz - 1) as usize] &= 0x3FFFFF,
                    _ => {}
                }
            }
            if ih == 2 {
                z = ONE - z;
                if carry != 0 {
                    z -= scalbn(ONE, q0);
                }
            }
        }

        // check if recomputation is needed
        if z == ZERO {
            let mut j = 0i32;
            for i in (jk..jz).rev() {
                j |= iq[i as usize];
            }
            if j == 0 {
                let mut k = 1usize;
                while jk >= k as i32 && iq[(jk - k as i32) as usize] == 0 {
                    k += 1;
                }
                for i in (jz + 1)..=(jz + k as i32) {
                    f[(jx + i) as usize] = ipio2[(jv + i) as usize] as f64;
                    let mut fw = 0.0;
                    for j in 0..=jx {
                        fw += x[j as usize] * f[(jx + i - j) as usize];
                    }
                    q[i as usize] = fw;
                }
                jz += k as i32;
                continue; // goto recompute
            }
        }

        // chop off zero terms
        if z == 0.0 {
            jz -= 1;
            q0 -= 24;
            while iq[jz as usize] == 0 {
                jz -= 1;
                q0 -= 24;
            }
        } else {
            // break z into 24-bit if necessary
            z = scalbn(z, -q0);
            if z >= TWO24 {
                let fw = (TWON24 * z) as i32 as f64;
                iq[jz as usize] = (z - TWO24 * fw) as i32;
                jz += 1;
                q0 += 24;
                iq[jz as usize] = fw as i32;
            } else {
                iq[jz as usize] = z as i32;
            }
        }

        // convert integer "bit" chunk to floating-point value
        let mut fw = scalbn(ONE, q0);
        for i in (0..=jz).rev() {
            q[i as usize] = fw * iq[i as usize] as f64;
            fw *= TWON24;
        }

        // compute PIo2[0..jp] * q[jz..0]
        for i in (0..=jz).rev() {
            let mut fw = 0.0;
            let mut k = 0;
            while k <= jp && k <= jz - i {
                fw += PIO2[k as usize] * q[(i + k) as usize];
                k += 1;
            }
            fq[(jz - i) as usize] = fw;
        }

        // compress fq[] into y[]
        match prec {
            0 => {
                let mut fw = 0.0;
                for i in (0..=jz).rev() {
                    fw += fq[i as usize];
                }
                y[0] = if ih == 0 { fw } else { -fw };
            }
            1 | 2 => {
                let mut fw = 0.0;
                for i in (0..=jz).rev() {
                    fw += fq[i as usize];
                }
                y[0] = if ih == 0 { fw } else { -fw };
                fw = fq[0] - fw;
                for i in 1..=jz {
                    fw += fq[i as usize];
                }
                y[1] = if ih == 0 { fw } else { -fw };
            }
            _ => {
                for i in (1..=jz).rev() {
                    let fw = fq[(i - 1) as usize] + fq[i as usize];
                    fq[i as usize] += fq[(i - 1) as usize] - fw;
                    fq[(i - 1) as usize] = fw;
                }
                for i in (2..=jz).rev() {
                    let fw = fq[(i - 1) as usize] + fq[i as usize];
                    fq[i as usize] += fq[(i - 1) as usize] - fw;
                    fq[(i - 1) as usize] = fw;
                }
                let mut fw = 0.0;
                for i in (2..=jz).rev() {
                    fw += fq[i as usize];
                }
                if ih == 0 {
                    y[0] = fq[0];
                    y[1] = fq[1];
                } else {
                    y[0] = -fq[0];
                    y[1] = -fq[1];
                }
                let _ = fw; // prec 3 keeps y[2]; double precision uses y[0]+y[1] only
            }
        }
        return n & 7;
    }
}

fn kernel_cos(x: f64, y: f64) -> f64 {
    const ONE: f64 = 1.00000000000000000000e+00;
    const C1: f64 = 4.16666666666666019037e-02;
    const C2: f64 = -1.38888888888741095749e-03;
    const C3: f64 = 2.48015872894767294178e-05;
    const C4: f64 = -2.75573143513906633035e-07;
    const C5: f64 = 2.08757232129817482790e-09;
    const C6: f64 = -1.13596475577881948265e-11;

    let ix = get_high_word(x) & 0x7FFF_FFFF;
    if ix < 0x3E40_0000 && x as i32 == 0 {
        return ONE;
    }
    let z = x * x;
    let r = z * (C1 + z * (C2 + z * (C3 + z * (C4 + z * (C5 + z * C6)))));
    if ix < 0x3FD3_3333 {
        ONE - (0.5 * z - (z * r - x * y))
    } else {
        let qx = if ix > 0x3FE9_0000 {
            0.28125
        } else {
            insert_words(ix - 0x0020_0000, 0)
        };
        let iz = 0.5 * z - qx;
        let a = ONE - qx;
        a - (iz - (z * r - x * y))
    }
}

fn kernel_sin(x: f64, y: f64, iy: i32) -> f64 {
    const HALF: f64 = 5.00000000000000000000e-01;
    const S1: f64 = -1.66666666666666324348e-01;
    const S2: f64 = 8.33333333332248946124e-03;
    const S3: f64 = -1.98412698298579493134e-04;
    const S4: f64 = 2.75573137070700676789e-06;
    const S5: f64 = -2.50507602534068634195e-08;
    const S6: f64 = 1.58969099521155010221e-10;

    let ix = get_high_word(x) & 0x7FFF_FFFF;
    if ix < 0x3E40_0000 && x as i32 == 0 {
        return x;
    }
    let z = x * x;
    let v = z * x;
    let r = S2 + z * (S3 + z * (S4 + z * (S5 + z * S6)));
    if iy == 0 {
        x + v * (S1 + z * r)
    } else {
        x - ((z * (HALF * y - v * r) - y) - v * S1)
    }
}

fn kernel_tan(x: f64, mut y: f64, iy: i32) -> f64 {
    static XXX: [f64; 16] = [
        3.33333333333334091986e-01,
        1.33333333333201242699e-01,
        5.39682539762260521377e-02,
        2.18694882948595424599e-02,
        8.86323982359930005737e-03,
        3.59207910759131235356e-03,
        1.45620945432529025516e-03,
        5.88041240820264096874e-04,
        2.46463134818469906812e-04,
        7.81794442939557092300e-05,
        7.14072491382608190305e-05,
        -1.85586374855275456654e-05,
        2.59073051863633712884e-05,
        1.00000000000000000000e+00, // one
        7.85398163397448278999e-01, // pio4
        3.06161699786838301793e-17, // pio4lo
    ];

    let mut x = x;
    let (one, pio4, pio4lo) = (XXX[13], XXX[14], XXX[15]);

    let hx = get_high_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ix < 0x3E30_0000 && x as i32 == 0 {
        let low = get_low_word(x);
        if ((ix | low as i32) | (iy + 1)) == 0 {
            return one / x.abs();
        }
        if iy == 1 {
            return x;
        }
        // compute -1 / (x+y) carefully
        let z = x + y;
        let w = z;
        let z = set_low_word(z, 0);
        let v = y - (z - x);
        let t = -one / w;
        let a = t;
        let t = set_low_word(t, 0);
        let s = one + t * z;
        return t + a * (s + t * v);
    }
    if ix >= 0x3FE5_9428 {
        if hx < 0 {
            x = -x;
            y = -y;
        }
        let z = pio4 - x;
        let w = pio4lo - y;
        x = z + w;
        y = 0.0;
    }
    let z = x * x;
    let w = z * z;
    let r = XXX[1] + w * (XXX[3] + w * (XXX[5] + w * (XXX[7] + w * (XXX[9] + w * XXX[11]))));
    let v = z * (XXX[2] + w * (XXX[4] + w * (XXX[6] + w * (XXX[8] + w * (XXX[10] + w * XXX[12])))));
    let s = z * x;
    let mut r = y + z * (s * (r + v) + y);
    r += XXX[0] * s;
    let w = x + r;
    if ix >= 0x3FE5_9428 {
        let v = iy as f64;
        return (1 - ((hx >> 30) & 2)) as f64 * (v - 2.0 * (x - (w * w / (w + v) - r)));
    }
    if iy == 1 {
        return w;
    }
    // compute -1.0 / (x+r) accurately
    let z = set_low_word(w, 0);
    let v = r - (z - x);
    let t = -1.0 / w;
    let a = t;
    let t = set_low_word(t, 0);
    let s = 1.0 + t * z;
    t + a * (s + t * v)
}

pub(crate) fn acos(x: f64) -> f64 {
    const ONE: f64 = 1.00000000000000000000e+00;
    const PI: f64 = 3.14159265358979311600e+00;
    const PIO2_HI: f64 = 1.57079632679489655800e+00;
    const PIO2_LO: f64 = 6.12323399573676603587e-17;
    const P_S0: f64 = 1.66666666666666657415e-01;
    const P_S1: f64 = -3.25565818622400915405e-01;
    const P_S2: f64 = 2.01212532134862925881e-01;
    const P_S3: f64 = -4.00555345006794114027e-02;
    const P_S4: f64 = 7.91534994289814532176e-04;
    const P_S5: f64 = 3.47933107596021167570e-05;
    const Q_S1: f64 = -2.40339491173441421878e+00;
    const Q_S2: f64 = 2.02094576023350569471e+00;
    const Q_S3: f64 = -6.88283971605453293030e-01;
    const Q_S4: f64 = 7.70381505559019352791e-02;

    let hx = get_high_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ix >= 0x3FF0_0000 {
        let lx = get_low_word(x);
        if ((ix - 0x3FF0_0000) | lx as i32) == 0 {
            if hx > 0 {
                return 0.0;
            }
            return PI + 2.0 * PIO2_LO;
        }
        return f64::NAN;
    }
    if ix < 0x3FE0_0000 {
        if ix <= 0x3C60_0000 {
            return PIO2_HI + PIO2_LO;
        }
        let z = x * x;
        let p = z * (P_S0 + z * (P_S1 + z * (P_S2 + z * (P_S3 + z * (P_S4 + z * P_S5)))));
        let q = ONE + z * (Q_S1 + z * (Q_S2 + z * (Q_S3 + z * Q_S4)));
        let r = p / q;
        return PIO2_HI - (x - (PIO2_LO - x * r));
    } else if hx < 0 {
        let z = (ONE + x) * 0.5;
        let p = z * (P_S0 + z * (P_S1 + z * (P_S2 + z * (P_S3 + z * (P_S4 + z * P_S5)))));
        let q = ONE + z * (Q_S1 + z * (Q_S2 + z * (Q_S3 + z * Q_S4)));
        let s = z.sqrt();
        let r = p / q;
        let w = r * s - PIO2_LO;
        PI - 2.0 * (s + w)
    } else {
        let z = (ONE - x) * 0.5;
        let s = z.sqrt();
        let df = set_low_word(s, 0);
        let c = (z - df * df) / (s + df);
        let p = z * (P_S0 + z * (P_S1 + z * (P_S2 + z * (P_S3 + z * (P_S4 + z * P_S5)))));
        let q = ONE + z * (Q_S1 + z * (Q_S2 + z * (Q_S3 + z * Q_S4)));
        let r = p / q;
        let w = r * s + c;
        2.0 * (df + w)
    }
}

pub(crate) fn acosh(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const LN2: f64 = 6.93147180559945286227e-01;
    let hx = get_high_word(x);
    let lx = get_low_word(x);
    if hx < 0x3FF0_0000 {
        return f64::NAN;
    } else if hx >= 0x41B0_0000 {
        if hx >= 0x7FF0_0000 {
            return x + x;
        }
        return log(x) + LN2;
    } else if ((hx - 0x3FF0_0000) | lx as i32) == 0 {
        return 0.0;
    } else if hx > 0x4000_0000 {
        let t = x * x;
        log(2.0 * x - ONE / (x + (t - ONE).sqrt()))
    } else {
        let t = x - ONE;
        log1p(t + (2.0 * t + t * t).sqrt())
    }
}

pub(crate) fn asin(x: f64) -> f64 {
    const ONE: f64 = 1.00000000000000000000e+00;
    const HUGE: f64 = 1.000e+300;
    const PIO2_HI: f64 = 1.57079632679489655800e+00;
    const PIO2_LO: f64 = 6.12323399573676603587e-17;
    const PIO4_HI: f64 = 7.85398163397448278999e-01;
    const P_S0: f64 = 1.66666666666666657415e-01;
    const P_S1: f64 = -3.25565818622400915405e-01;
    const P_S2: f64 = 2.01212532134862925881e-01;
    const P_S3: f64 = -4.00555345006794114027e-02;
    const P_S4: f64 = 7.91534994289814532176e-04;
    const P_S5: f64 = 3.47933107596021167570e-05;
    const Q_S1: f64 = -2.40339491173441421878e+00;
    const Q_S2: f64 = 2.02094576023350569471e+00;
    const Q_S3: f64 = -6.88283971605453293030e-01;
    const Q_S4: f64 = 7.70381505559019352791e-02;

    let mut t = 0.0;
    let hx = get_high_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ix >= 0x3FF0_0000 {
        let lx = get_low_word(x);
        if ((ix - 0x3FF0_0000) | lx as i32) == 0 {
            return x * PIO2_HI + x * PIO2_LO;
        }
        return f64::NAN;
    } else if ix < 0x3FE0_0000 {
        if ix < 0x3E40_0000 {
            if HUGE + x > ONE {
                return x;
            }
        } else {
            t = x * x;
        }
        let p = t * (P_S0 + t * (P_S1 + t * (P_S2 + t * (P_S3 + t * (P_S4 + t * P_S5)))));
        let q = ONE + t * (Q_S1 + t * (Q_S2 + t * (Q_S3 + t * Q_S4)));
        let w = p / q;
        return x + x * w;
    }
    let w0 = ONE - x.abs();
    let t = w0 * 0.5;
    let p = t * (P_S0 + t * (P_S1 + t * (P_S2 + t * (P_S3 + t * (P_S4 + t * P_S5)))));
    let q = ONE + t * (Q_S1 + t * (Q_S2 + t * (Q_S3 + t * Q_S4)));
    let s = t.sqrt();
    let t = if ix >= 0x3FEF_3333 {
        let w = p / q;
        PIO2_HI - (2.0 * (s + s * w) - PIO2_LO)
    } else {
        let w = set_low_word(s, 0);
        let c = (t - w * w) / (s + w);
        let r = p / q;
        let p = 2.0 * s * r - (PIO2_LO - 2.0 * c);
        let q = PIO4_HI - 2.0 * w;
        PIO4_HI - (p - q)
    };
    if hx > 0 {
        t
    } else {
        -t
    }
}

pub(crate) fn asinh(x: f64) -> f64 {
    const ONE: f64 = 1.00000000000000000000e+00;
    const LN2: f64 = 6.93147180559945286227e-01;
    const HUGE: f64 = 1.00000000000000000000e+300;

    let hx = get_high_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ix >= 0x7FF0_0000 {
        return x + x;
    }
    if ix < 0x3E30_0000 && HUGE + x > ONE {
        return x;
    }
    let w = if ix > 0x41B0_0000 {
        log(x.abs()) + LN2
    } else if ix > 0x4000_0000 {
        let t = x.abs();
        log(2.0 * t + ONE / ((x * x + ONE).sqrt() + t))
    } else {
        let t = x * x;
        log1p(x.abs() + t / (ONE + (ONE + t).sqrt()))
    };
    if hx > 0 {
        w
    } else {
        -w
    }
}

pub(crate) fn atan(x: f64) -> f64 {
    static ATAN_HI: [f64; 4] = [
        4.63647609000806093515e-01,
        7.85398163397448278999e-01,
        9.82793723247329054082e-01,
        1.57079632679489655800e+00,
    ];
    static ATAN_LO: [f64; 4] = [
        2.26987774529616870924e-17,
        3.06161699786838301793e-17,
        1.39033110312309984516e-17,
        6.12323399573676603587e-17,
    ];
    static A_T: [f64; 11] = [
        3.33333333333329318027e-01,
        -1.99999999998764832476e-01,
        1.42857142725034663711e-01,
        -1.11111104054623557880e-01,
        9.09088713343650656196e-02,
        -7.69187620504482999495e-02,
        6.66107313738753120669e-02,
        -5.83357013379057348645e-02,
        4.97687799461593236017e-02,
        -3.65315727442169155270e-02,
        1.62858201153657823623e-02,
    ];
    const ONE: f64 = 1.0;
    const HUGE: f64 = 1.0e300;

    let mut x = x;
    let hx = get_high_word(x);
    let ix = hx & 0x7FFF_FFFF;
    let id: i32;
    if ix >= 0x4410_0000 {
        let low = get_low_word(x);
        if ix > 0x7FF0_0000 || (ix == 0x7FF0_0000 && low != 0) {
            return x + x;
        }
        return if hx > 0 {
            ATAN_HI[3] + ATAN_LO[3]
        } else {
            -ATAN_HI[3] - ATAN_LO[3]
        };
    }
    if ix < 0x3FDC_0000 {
        if ix < 0x3E40_0000 && HUGE + x > ONE {
            return x;
        }
        id = -1;
    } else {
        x = x.abs();
        if ix < 0x3FF3_0000 {
            if ix < 0x3FE6_0000 {
                id = 0;
                x = (2.0 * x - ONE) / (2.0 + x);
            } else {
                id = 1;
                x = (x - ONE) / (x + ONE);
            }
        } else if ix < 0x4003_8000 {
            id = 2;
            x = (x - 1.5) / (ONE + 1.5 * x);
        } else {
            id = 3;
            x = -1.0 / x;
        }
    }
    let mut z = x * x;
    let w = z * z;
    let s1 = z
        * (A_T[0] + w * (A_T[2] + w * (A_T[4] + w * (A_T[6] + w * (A_T[8] + w * A_T[10])))));
    let s2 = w * (A_T[1] + w * (A_T[3] + w * (A_T[5] + w * (A_T[7] + w * A_T[9]))));
    if id < 0 {
        x - x * (s1 + s2)
    } else {
        z = ATAN_HI[id as usize] - ((x * (s1 + s2) - ATAN_LO[id as usize]) - x);
        if hx < 0 {
            -z
        } else {
            z
        }
    }
}

pub(crate) fn atan2(y: f64, x: f64) -> f64 {
    const TINY: f64 = 1.0e-300;
    const ZERO: f64 = 0.0;
    const PI_O_4: f64 = 7.8539816339744827900E-01;
    const PI_O_2: f64 = 1.5707963267948965580E+00;
    const PI: f64 = 3.1415926535897931160E+00;
    const PI_LO: f64 = 1.2246467991473531772E-16;

    let hx = get_high_word(x);
    let lx = get_low_word(x);
    let ix = hx & 0x7FFF_FFFF;
    let hy = get_high_word(y);
    let ly = get_low_word(y);
    let iy = hy & 0x7FFF_FFFF;
    if ((ix as u32) | ((lx | lx.wrapping_neg()) >> 31)) > 0x7FF0_0000
        || ((iy as u32) | ((ly | ly.wrapping_neg()) >> 31)) > 0x7FF0_0000
    {
        return x + y;
    }
    if (hx.wrapping_sub(0x3FF0_0000) | lx as i32) == 0 {
        return atan(y);
    }
    let m = ((hy >> 31) & 1) | ((hx >> 30) & 2);

    if (iy | ly as i32) == 0 {
        match m {
            0 | 1 => return y,
            2 => return PI + TINY,
            _ => return -PI - TINY,
        }
    }
    if (ix | lx as i32) == 0 {
        return if hy < 0 { -PI_O_2 - TINY } else { PI_O_2 + TINY };
    }

    if ix == 0x7FF0_0000 {
        if iy == 0x7FF0_0000 {
            match m {
                0 => return PI_O_4 + TINY,
                1 => return -PI_O_4 - TINY,
                2 => return 3.0 * PI_O_4 + TINY,
                _ => return -3.0 * PI_O_4 - TINY,
            }
        }
        match m {
            0 => return ZERO,
            1 => return -ZERO,
            2 => return PI + TINY,
            _ => return -PI - TINY,
        }
    }
    if iy == 0x7FF0_0000 {
        return if hy < 0 { -PI_O_2 - TINY } else { PI_O_2 + TINY };
    }

    let k = (iy - ix) >> 20;
    let z = if k > 60 {
        PI_O_2 + 0.5 * PI_LO
    } else if hx < 0 && k < -60 {
        0.0
    } else {
        atan((y / x).abs())
    };
    match m {
        0 => z,
        1 => -z,
        2 => PI - (z - PI_LO),
        _ => (z - PI_LO) - PI,
    }
}

pub(crate) fn cos(x: f64) -> f64 {
    let mut y = [0.0f64; 2];
    let ix = get_high_word(x) & 0x7FFF_FFFF;
    if ix <= 0x3FE9_21FB {
        kernel_cos(x, 0.0)
    } else if ix >= 0x7FF0_0000 {
        x - x
    } else {
        let n = rem_pio2(x, &mut y);
        match n & 3 {
            0 => kernel_cos(y[0], y[1]),
            1 => -kernel_sin(y[0], y[1], 1),
            2 => -kernel_cos(y[0], y[1]),
            _ => kernel_sin(y[0], y[1], 1),
        }
    }
}

#[allow(unused_assignments)] // ported C initializes before branching
pub(crate) fn exp(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const O_THRESHOLD: f64 = 7.09782712893383973096e+02;
    const U_THRESHOLD: f64 = -7.45133219101941108420e+02;
    static LN2_HI: [f64; 2] = [6.93147180369123816490e-01, -6.93147180369123816490e-01];
    static LN2_LO: [f64; 2] = [1.90821492927058770002e-10, -1.90821492927058770002e-10];
    static HALF: [f64; 2] = [0.5, -0.5];
    const INVLN2: f64 = 1.44269504088896338700e+00;
    const P1: f64 = 1.66666666666666019037e-01;
    const P2: f64 = -2.77777777770155933842e-03;
    const P3: f64 = 6.61375632143793436117e-05;
    const P4: f64 = -1.65339022054652515390e-06;
    const P5: f64 = 4.13813679705723846039e-08;
    const E: f64 = 2.718281828459045;
    const HUGE: f64 = 1.0e+300;
    const TWOM1000: f64 = 9.33263618503218878990e-302;
    const TWO1023: f64 = 8.988465674311579539e307;

    let mut x = x;
    let mut hi = 0.0f64;
    let mut lo = 0.0f64;
    let mut hx = get_high_word(x) as u32;
    let xsb = ((hx >> 31) & 1) as i32;
    hx &= 0x7FFF_FFFF;

    if hx >= 0x4086_2E42 {
        if hx >= 0x7FF0_0000 {
            let lx = get_low_word(x);
            if ((hx & 0xFFFFF) | lx) != 0 {
                return x + x;
            }
            return if xsb == 0 { x } else { 0.0 };
        }
        if x > O_THRESHOLD {
            return HUGE * HUGE;
        }
        if x < U_THRESHOLD {
            return TWOM1000 * TWOM1000;
        }
    }

    let mut k = 0i32;
    if hx > 0x3FD6_2E42 {
        if hx < 0x3FF0_A2B2 {
            if x == 1.0 {
                return E;
            }
            hi = x - LN2_HI[xsb as usize];
            lo = LN2_LO[xsb as usize];
            k = 1 - xsb - xsb;
        } else {
            k = (INVLN2 * x + HALF[xsb as usize]) as i32;
            let t = k as f64;
            hi = x - t * LN2_HI[0];
            lo = t * LN2_LO[0];
        }
        x = hi - lo;
    } else if hx < 0x3E30_0000 {
        if HUGE + x > ONE {
            return ONE + x;
        }
    }

    let t = x * x;
    let twopk = if k >= -1021 {
        insert_words(0x3FF0_0000 + (((k as u32) << 20) as i32), 0)
    } else {
        insert_words(0x3FF0_0000 + (((k + 1000) as u32) << 20) as i32, 0)
    };
    let c = x - t * (P1 + t * (P2 + t * (P3 + t * (P4 + t * P5))));
    if k == 0 {
        return ONE - ((x * c) / (c - 2.0) - x);
    }
    let y = ONE - ((lo - (x * c) / (2.0 - c)) - hi);
    if k >= -1021 {
        if k == 1024 {
            y * 2.0 * TWO1023
        } else {
            y * twopk
        }
    } else {
        y * twopk * TWOM1000
    }
}

pub(crate) fn atanh(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const HUGE: f64 = 1e300;
    const ZERO: f64 = 0.0;

    let mut x = x;
    let hx = get_high_word(x);
    let lx = get_low_word(x);
    let ix = hx & 0x7FFF_FFFF;
    if ((ix as u32) | ((lx | lx.wrapping_neg()) >> 31)) > 0x3FF0_0000 {
        return f64::NAN;
    }
    if ix == 0x3FF0_0000 {
        return if x > 0.0 { f64::INFINITY } else { f64::NEG_INFINITY };
    }
    if ix < 0x3E30_0000 && (HUGE + x) > ZERO {
        return x;
    }
    x = set_high_word(x, ix);
    let t = if ix < 0x3FE0_0000 {
        let t = x + x;
        0.5 * log1p(t + t * x / (ONE - x))
    } else {
        0.5 * log1p((x + x) / (ONE - x))
    };
    if hx >= 0 {
        t
    } else {
        -t
    }
}

pub(crate) fn log(x: f64) -> f64 {
    const LN2_HI: f64 = 6.93147180369123816490e-01;
    const LN2_LO: f64 = 1.90821492927058770002e-10;
    const TWO54: f64 = 1.80143985094819840000e+16;
    const LG1: f64 = 6.666666666666735130e-01;
    const LG2: f64 = 3.999999999940941908e-01;
    const LG3: f64 = 2.857142874366239149e-01;
    const LG4: f64 = 2.222219843214978396e-01;
    const LG5: f64 = 1.818357216161805012e-01;
    const LG6: f64 = 1.531383769920937332e-01;
    const LG7: f64 = 1.479819860511658591e-01;
    const ZERO: f64 = 0.0;

    let mut x = x;
    let mut hx = get_high_word(x);
    let lx = get_low_word(x);
    let mut k = 0i32;
    if hx < 0x0010_0000 {
        if ((hx & 0x7FFF_FFFF) | lx as i32) == 0 {
            return f64::NEG_INFINITY;
        }
        if hx < 0 {
            return f64::NAN;
        }
        k -= 54;
        x *= TWO54;
        hx = get_high_word(x);
    }
    if hx >= 0x7FF0_0000 {
        return x + x;
    }
    k += (hx >> 20) - 1023;
    hx &= 0x000F_FFFF;
    let i = (hx + 0x95F64) & 0x100000;
    x = set_high_word(x, hx | (i ^ 0x3FF0_0000));
    k += i >> 20;
    let f = x - 1.0;
    if (0x000F_FFFF & (2 + hx)) < 3 {
        if f == ZERO {
            if k == 0 {
                return ZERO;
            }
            let dk = k as f64;
            return dk * LN2_HI + dk * LN2_LO;
        }
        let r = f * f * (0.5 - 0.33333333333333333 * f);
        if k == 0 {
            return f - r;
        }
        let dk = k as f64;
        return dk * LN2_HI - ((r - dk * LN2_LO) - f);
    }
    let s = f / (2.0 + f);
    let dk = k as f64;
    let z = s * s;
    let mut i = hx - 0x6147A;
    let w = z * z;
    let j = 0x6B851 - hx;
    let t1 = w * (LG2 + w * (LG4 + w * LG6));
    let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
    i |= j;
    let r = t2 + t1;
    if i > 0 {
        let hfsq = 0.5 * f * f;
        if k == 0 {
            f - (hfsq - s * (hfsq + r))
        } else {
            dk * LN2_HI - ((hfsq - (s * (hfsq + r) + dk * LN2_LO)) - f)
        }
    } else if k == 0 {
        f - s * (f - r)
    } else {
        dk * LN2_HI - ((s * (f - r) - dk * LN2_LO) - f)
    }
}

pub(crate) fn log1p(x: f64) -> f64 {
    const LN2_HI: f64 = 6.93147180369123816490e-01;
    const LN2_LO: f64 = 1.90821492927058770002e-10;
    const TWO54: f64 = 1.80143985094819840000e+16;
    const LP1: f64 = 6.666666666666735130e-01;
    const LP2: f64 = 3.999999999940941908e-01;
    const LP3: f64 = 2.857142874366239149e-01;
    const LP4: f64 = 2.222219843214978396e-01;
    const LP5: f64 = 1.818357216161805012e-01;
    const LP6: f64 = 1.531383769920937332e-01;
    const LP7: f64 = 1.479819860511658591e-01;
    const ZERO: f64 = 0.0;

    let x = x;
    let hx = get_high_word(x);
    let ax = hx & 0x7FFF_FFFF;
    let mut k = 1i32;
    let mut f = x;
    let mut hu = 1i32;
    let mut c = 0.0f64;

    if hx < 0x3FDA_827A {
        if ax >= 0x3FF0_0000 {
            if x == -1.0 {
                return f64::NEG_INFINITY;
            }
            return f64::NAN;
        }
        if ax < 0x3E20_0000 {
            if TWO54 + x > ZERO && ax < 0x3C90_0000 {
                return x;
            }
            return x - x * x * 0.5;
        }
        if hx > 0 || hx <= 0xBFD2_BEC4_u32 as i32 {
            k = 0;
            f = x;
            hu = 1;
        }
    }
    if hx >= 0x7FF0_0000 {
        return x + x;
    }
    if k != 0 {
        let mut u;
        if hx < 0x4340_0000 {
            u = 1.0 + x;
            hu = get_high_word(u);
            k = (hu >> 20) - 1023;
            c = if k > 0 { 1.0 - (u - x) } else { x - (u - 1.0) };
            c /= u;
        } else {
            u = x;
            hu = get_high_word(u);
            k = (hu >> 20) - 1023;
            c = 0.0;
        }
        hu &= 0x000F_FFFF;
        if hu < 0x6A09E {
            u = set_high_word(u, hu | 0x3FF0_0000);
        } else {
            k += 1;
            u = set_high_word(u, hu | 0x3FE0_0000);
            hu = (0x0010_0000 - hu) >> 2;
        }
        f = u - 1.0;
    }
    let hfsq = 0.5 * f * f;
    if hu == 0 {
        if f == ZERO {
            if k == 0 {
                return ZERO;
            }
            c += k as f64 * LN2_LO;
            return k as f64 * LN2_HI + c;
        }
        let r = hfsq * (1.0 - 0.66666666666666666 * f);
        if k == 0 {
            return f - r;
        }
        return k as f64 * LN2_HI - ((r - (k as f64 * LN2_LO + c)) - f);
    }
    let s = f / (2.0 + f);
    let z = s * s;
    let r = z
        * (LP1 + z * (LP2 + z * (LP3 + z * (LP4 + z * (LP5 + z * (LP6 + z * LP7))))));
    if k == 0 {
        f - (hfsq - s * (hfsq + r))
    } else {
        k as f64 * LN2_HI - ((hfsq - (s * (hfsq + r) + (k as f64 * LN2_LO + c))) - f)
    }
}

static K_LOG_LG: [f64; 7] = [
    6.666666666666735130e-01,
    3.999999999940941908e-01,
    2.857142874366239149e-01,
    2.222219843214978396e-01,
    1.818357216161805012e-01,
    1.531383769920937332e-01,
    1.479819860511658591e-01,
];

#[inline]
fn k_log1p(f: f64) -> f64 {
    let s = f / (2.0 + f);
    let z = s * s;
    let w = z * z;
    let t1 = w * (K_LOG_LG[1] + w * (K_LOG_LG[3] + w * K_LOG_LG[5]));
    let t2 = z * (K_LOG_LG[0] + w * (K_LOG_LG[2] + w * (K_LOG_LG[4] + w * K_LOG_LG[6])));
    let r = t2 + t1;
    let hfsq = 0.5 * f * f;
    s * (hfsq + r)
}

pub(crate) fn log2(x: f64) -> f64 {
    const TWO54: f64 = 1.80143985094819840000e+16;
    const IVLN2_HI: f64 = 1.44269504072144627571e+00;
    const IVLN2_LO: f64 = 1.67517131648865118353e-10;

    let mut x = x;
    let mut hx = get_high_word(x);
    let lx = get_low_word(x);
    let mut k = 0i32;
    if hx < 0x0010_0000 {
        if ((hx & 0x7FFF_FFFF) | lx as i32) == 0 {
            return f64::NEG_INFINITY;
        }
        if hx < 0 {
            return f64::NAN;
        }
        k -= 54;
        x *= TWO54;
        hx = get_high_word(x);
    }
    if hx >= 0x7FF0_0000 {
        return x + x;
    }
    if hx == 0x3FF0_0000 && lx == 0 {
        return 0.0;
    }
    k += (hx >> 20) - 1023;
    hx &= 0x000F_FFFF;
    let i = (hx + 0x95F64) & 0x100000;
    x = set_high_word(x, hx | (i ^ 0x3FF0_0000));
    k += i >> 20;
    let y = k as f64;
    let f = x - 1.0;
    let hfsq = 0.5 * f * f;
    let r = k_log1p(f);

    let mut hi = f - hfsq;
    hi = set_low_word(hi, 0);
    let lo = (f - hi) - hfsq + r;
    let mut val_hi = hi * IVLN2_HI;
    let mut val_lo = (lo + hi) * IVLN2_LO + lo * IVLN2_HI;

    let w = y + val_hi;
    val_lo += (y - w) + val_hi;
    val_hi = w;

    val_lo + val_hi
}

pub(crate) fn log10(x: f64) -> f64 {
    const TWO54: f64 = 1.80143985094819840000e+16;
    const IVLN10: f64 = 4.34294481903251816668e-01;
    const LOG10_2_HI: f64 = 3.01029995663611771306e-01;
    const LOG10_2_LO: f64 = 3.69423907715893078616e-13;

    let mut x = x;
    let mut hx = get_high_word(x);
    let mut lx = get_low_word(x);
    let mut k = 0i32;
    if hx < 0x0010_0000 {
        if ((hx & 0x7FFF_FFFF) | lx as i32) == 0 {
            return f64::NEG_INFINITY;
        }
        if hx < 0 {
            return f64::NAN;
        }
        k -= 54;
        x *= TWO54;
        hx = get_high_word(x);
        lx = get_low_word(x);
    }
    if hx >= 0x7FF0_0000 {
        return x + x;
    }
    if hx == 0x3FF0_0000 && lx == 0 {
        return 0.0;
    }
    k += (hx >> 20) - 1023;

    let i = ((k as u32) & 0x8000_0000) >> 31;
    hx = (hx & 0x000F_FFFF) | (((0x3FF - i as i32) << 20));
    let y = k as f64 + i as f64;
    x = set_high_word(x, hx);
    x = set_low_word(x, lx);

    let z = y * LOG10_2_LO + IVLN10 * log(x);
    z + y * LOG10_2_HI
}

#[allow(unused_assignments)] // ported C initializes before branching
pub(crate) fn expm1(x: f64) -> f64 {
    const ONE: f64 = 1.0;
    const TINY: f64 = 1.0e-300;
    const O_THRESHOLD: f64 = 7.09782712893383973096e+02;
    const LN2_HI: f64 = 6.93147180369123816490e-01;
    const LN2_LO: f64 = 1.90821492927058770002e-10;
    const INVLN2: f64 = 1.44269504088896338700e+00;
    const Q1: f64 = -3.33333333333331316428e-02;
    const Q2: f64 = 1.58730158725481460165e-03;
    const Q3: f64 = -7.93650757867487942473e-05;
    const Q4: f64 = 4.00821782732936239552e-06;
    const Q5: f64 = -2.01099218183624371326e-07;
    const HUGE: f64 = 1.0e+300;

    let mut x = x;
    let mut hx = get_high_word(x) as u32;
    let xsb = hx & 0x8000_0000;
    hx &= 0x7FFF_FFFF;

    if hx >= 0x4043_687A {
        if hx >= 0x4086_2E42 {
            if hx >= 0x7FF0_0000 {
                let low = get_low_word(x);
                if ((hx & 0xFFFFF) | low) != 0 {
                    return x + x;
                }
                return if xsb == 0 { x } else { -1.0 };
            }
            if x > O_THRESHOLD {
                return HUGE * HUGE;
            }
        }
        if xsb != 0 && x + TINY < 0.0 {
            return TINY - ONE;
        }
    }

    let mut k = 0i32;
    let mut hi = 0.0f64;
    let mut lo = 0.0f64;
    let mut c = 0.0f64;
    if hx > 0x3FD6_2E42 {
        if hx < 0x3FF0_A2B2 {
            if xsb == 0 {
                hi = x - LN2_HI;
                lo = LN2_LO;
                k = 1;
            } else {
                hi = x + LN2_HI;
                lo = -LN2_LO;
                k = -1;
            }
        } else {
            k = (INVLN2 * x + if xsb == 0 { 0.5 } else { -0.5 }) as i32;
            let t = k as f64;
            hi = x - t * LN2_HI;
            lo = t * LN2_LO;
        }
        x = hi - lo;
        c = (hi - x) - lo;
    } else if hx < 0x3C90_0000 {
        let t = HUGE + x;
        return x - (t - (HUGE + x));
    }

    let hfx = 0.5 * x;
    let hxs = x * hfx;
    let r1 = ONE + hxs * (Q1 + hxs * (Q2 + hxs * (Q3 + hxs * (Q4 + hxs * Q5))));
    let t = 3.0 - r1 * hfx;
    let mut e = hxs * ((r1 - t) / (6.0 - x * t));
    if k == 0 {
        return x - (x * e - hxs);
    }
    let twopk = insert_words(0x3FF0_0000 + (((k as u32) << 20) as i32), 0);
    e = x * (e - c) - c;
    e -= hxs;
    if k == -1 {
        return 0.5 * (x - e) - 0.5;
    }
    if k == 1 {
        if x < -0.25 {
            return -2.0 * (e - (x + 0.5));
        }
        return ONE + 2.0 * (x - e);
    }
    if k <= -2 || k > 56 {
        let mut y = ONE - (e - x);
        if k == 1024 {
            y = y * 2.0 * 8.98846567431158e+307;
        } else {
            y = y * twopk;
        }
        return y - ONE;
    }
    let mut t = ONE;
    if k < 20 {
        t = set_high_word(t, 0x3FF0_0000 - (0x20_0000 >> k));
        let mut y = t - (e - x);
        y *= twopk;
        y
    } else {
        t = set_high_word(t, (0x3FF - k) << 20);
        let mut y = x - (e + t);
        y += ONE;
        y * twopk
    }
}

pub(crate) fn cbrt(x: f64) -> f64 {
    const B1: u32 = 715094163;
    const B2: u32 = 696219795;
    const P0: f64 = 1.87595182427177009643;
    const P1: f64 = -1.88497979543377169875;
    const P2: f64 = 1.621429720105354466140;
    const P3: f64 = -0.758397934778766047437;
    const P4: f64 = 0.145996192886612446982;

    let mut hx = get_high_word(x);
    let low = get_low_word(x);
    let sign = (hx & 0x8000_0000u32 as i32) as u32;
    hx ^= sign as i32;
    if hx >= 0x7FF0_0000 {
        return x + x;
    }
    let mut t = 0.0f64;
    if hx < 0x0010_0000 {
        if (hx | low as i32) == 0 {
            return x;
        }
        t = set_high_word(t, 0x4350_0000);
        t *= x;
        let high = get_high_word(t) as u32;
        t = insert_words((sign | ((high & 0x7FFF_FFFF) / 3 + B2)) as i32, 0);
    } else {
        t = insert_words((sign | ((hx as u32) / 3 + B1)) as i32, 0);
    }

    let mut r = (t * t) * (t / x);
    t *= (P0 + r * (P1 + r * P2)) + ((r * r) * r) * (P3 + r * P4);

    let mut bits = t.to_bits();
    bits = bits.wrapping_add(0x80000000) & 0xFFFF_FFFF_C000_0000;
    t = f64::from_bits(bits);

    let s = t * t;
    r = x / s;
    let w = t + t;
    r = (r - t) / (w + r);
    t += t * r;

    t
}

pub(crate) fn sin(x: f64) -> f64 {
    let mut y = [0.0f64; 2];
    let ix = get_high_word(x) & 0x7FFF_FFFF;
    if ix <= 0x3FE9_21FB {
        kernel_sin(x, 0.0, 0)
    } else if ix >= 0x7FF0_0000 {
        x - x
    } else {
        let n = rem_pio2(x, &mut y);
        match n & 3 {
            0 => kernel_sin(y[0], y[1], 1),
            1 => kernel_cos(y[0], y[1]),
            2 => -kernel_sin(y[0], y[1], 1),
            _ => -kernel_cos(y[0], y[1]),
        }
    }
}

pub(crate) fn tan(x: f64) -> f64 {
    let mut y = [0.0f64; 2];
    let ix = get_high_word(x) & 0x7FFF_FFFF;
    if ix <= 0x3FE9_21FB {
        kernel_tan(x, 0.0, 1)
    } else if ix >= 0x7FF0_0000 {
        x - x
    } else {
        let n = rem_pio2(x, &mut y);
        kernel_tan(y[0], y[1], 1 - ((n & 1) << 1))
    }
}

pub(crate) fn cosh(x: f64) -> f64 {
    const KCOSH_OVERFLOW: f64 = 710.4758600739439;
    const ONE: f64 = 1.0;
    const HALF: f64 = 0.5;
    const HUGE: f64 = 1.0e+300;

    let ix = get_high_word(x) & 0x7FFF_FFFF;

    if ix < 0x3FD6_2E43 {
        let t = expm1(x.abs());
        let w = ONE + t;
        if ix < 0x3C80_0000 {
            return w;
        }
        return ONE + (t * t) / (w + w);
    }

    if ix < 0x4036_0000 {
        let t = exp(x.abs());
        return HALF * t + HALF / t;
    }

    if ix < 0x4086_2E42 {
        return HALF * exp(x.abs());
    }

    if x.abs() <= KCOSH_OVERFLOW {
        let w = exp(HALF * x.abs());
        let t = HALF * w;
        return t * w;
    }

    if ix >= 0x7FF0_0000 {
        return x * x;
    }

    HUGE * HUGE
}

pub(crate) fn pow(x: f64, y: f64) -> f64 {
    static BP: [f64; 2] = [1.0, 1.5];
    static DP_H: [f64; 2] = [0.0, 5.84962487220764160156e-01];
    static DP_L: [f64; 2] = [0.0, 1.35003920212974897128e-08];
    const ZERO: f64 = 0.0;
    const ONE: f64 = 1.0;
    const TWO53: f64 = 9007199254740992.0;
    const HUGE: f64 = 1.0e300;
    const TINY: f64 = 1.0e-300;
    const L1: f64 = 5.99999999999994648725e-01;
    const L2: f64 = 4.28571428578550184252e-01;
    const L3: f64 = 3.33333329818377432918e-01;
    const L4: f64 = 2.72728123808534006489e-01;
    const L5: f64 = 2.30660745775561754067e-01;
    const L6: f64 = 2.06975017800338417784e-01;
    const P1: f64 = 1.66666666666666019037e-01;
    const P2: f64 = -2.77777777770155933842e-03;
    const P3: f64 = 6.61375632143793436117e-05;
    const P4: f64 = -1.65339022054652515390e-06;
    const P5: f64 = 4.13813679705723846039e-08;
    const LG2: f64 = 6.93147180559945286227e-01;
    const LG2_H: f64 = 6.93147182464599609375e-01;
    const LG2_L: f64 = -1.90465429995776804525e-09;
    const OVT: f64 = 8.0085662595372944372e-0017;
    const CP: f64 = 9.61796693925975554329e-01;
    const CP_H: f64 = 9.61796700954437255859e-01;
    const CP_L: f64 = -7.02846165095275826516e-09;
    const IVLN2: f64 = 1.44269504088896338700e+00;
    const IVLN2_H: f64 = 1.44269502162933349609e+00;
    const IVLN2_L: f64 = 1.92596299112661746887e-08;

    let hx = get_high_word(x);
    let lx = get_low_word(x);
    let hy = get_high_word(y);
    let ly = get_low_word(y);
    let mut ix = hx & 0x7fff_ffff;
    let iy = hy & 0x7fff_ffff;

    if (iy | ly as i32) == 0 {
        return ONE;
    }

    if ix > 0x7ff00000
        || (ix == 0x7ff00000 && lx != 0)
        || iy > 0x7ff00000
        || (iy == 0x7ff00000 && ly != 0)
    {
        return x + y;
    }

    // yisint: 0 not an integer, 1 odd integer, 2 even integer (only decided when x < 0)
    let mut yisint = 0i32;
    if hx < 0 {
        if iy >= 0x43400000 {
            yisint = 2;
        } else if iy >= 0x3ff00000 {
            let k = (iy >> 20) - 0x3ff;
            if k > 20 {
                let j = (ly >> (52 - k)) as i32;
                if (j << (52 - k)) == ly as i32 {
                    yisint = 2 - (j & 1);
                }
            } else if ly == 0 {
                let j = iy >> (20 - k);
                if (j << (20 - k)) == iy {
                    yisint = 2 - (j & 1);
                }
            }
        }
    }

    if ly == 0 {
        if iy == 0x7ff00000 {
            if ((ix - 0x3ff00000) | lx as i32) == 0 {
                return y - y;
            } else if ix >= 0x3ff00000 {
                return if hy >= 0 { y } else { ZERO };
            } else {
                return if hy < 0 { -y } else { ZERO };
            }
        }
        if iy == 0x3ff00000 {
            return if hy < 0 { ONE / x } else { x };
        }
        if hy == 0x40000000 {
            return x * x;
        }
        if hy == 0x3fe00000 && hx >= 0 {
            return x.sqrt();
        }
    }

    let mut ax = x.abs();
    if lx == 0 {
        if ix == 0x7ff00000 || ix == 0 || ix == 0x3ff00000 {
            let mut z = ax;
            if hy < 0 {
                z = ONE / z;
            }
            if hx < 0 {
                if ((ix - 0x3ff00000) | yisint) == 0 {
                    z = f64::NAN;
                } else if yisint == 1 {
                    z = -z;
                }
            }
            return z;
        }
    }

    let n0 = (hx >> 31) + 1;

    if (n0 | yisint) == 0 {
        return f64::NAN;
    }

    let s = if (n0 | (yisint - 1)) == 0 { -ONE } else { ONE };

    let (t1, t2) = if iy > 0x41e00000 {
        // |y| is huge
        if iy > 0x43f00000 {
            if ix <= 0x3fefffff {
                return if hy < 0 { HUGE * HUGE } else { TINY * TINY };
            }
            if ix >= 0x3ff00000 {
                return if hy > 0 { HUGE * HUGE } else { TINY * TINY };
            }
        }
        // over/underflow if x is not close to one
        if ix < 0x3fefffff {
            return if hy < 0 { s * HUGE * HUGE } else { s * TINY * TINY };
        }
        if ix > 0x3ff00000 {
            return if hy > 0 { s * HUGE * HUGE } else { s * TINY * TINY };
        }
        // now |1-x| is tiny <= 2**-20: log(x) by x-x^2/2+x^3/3-x^4/4
        let t = ax - ONE;
        let w = (t * t) * (0.5 - t * (0.3333333333333333333333 - t * 0.25));
        let u = IVLN2_H * t;
        let v = t * IVLN2_L - w * IVLN2;
        let mut t1 = u + v;
        t1 = set_low_word(t1, 0);
        let t2 = v - (t1 - u);
        (t1, t2)
    } else {
        let mut t_h;
        let mut t_l;
        let mut n = 0i32;
        // take care subnormal number
        if ix < 0x00100000 {
            ax *= TWO53;
            n -= 53;
            ix = get_high_word(ax);
        }
        n += (ix >> 20) - 0x3ff;
        let j = ix & 0x000fffff;
        // determine interval
        ix = j | 0x3ff00000;
        let k = if j <= 0x3988E {
            0 // |x|<sqrt(3/2)
        } else if j < 0xBB67A {
            1 // |x|<sqrt(3)
        } else {
            n += 1;
            ix -= 0x00100000;
            0
        };
        ax = set_high_word(ax, ix);

        // compute ss = s_h+s_l = (x-1)/(x+1) or (x-1.5)/(x+1.5)
        let u = ax - BP[k as usize];
        let v = ONE / (ax + BP[k as usize]);
        let ss = u * v;
        let s_h = set_low_word(ss, 0);
        // t_h = ax+bp[k] high word
        t_h = set_high_word(ZERO, ((ix >> 1) | 0x20000000) + 0x00080000 + (k << 18));
        t_l = ax - (t_h - BP[k as usize]);
        let s_l = v * ((u - s_h * t_h) - s_h * t_l);
        // compute log(ax)
        let mut s2 = ss * ss;
        let mut r = s2 * s2 * (L1 + s2 * (L2 + s2 * (L3 + s2 * (L4 + s2 * (L5 + s2 * L6)))));
        r += s_l * (s_h + ss);
        s2 = s_h * s_h;
        t_h = set_low_word(3.0 + s2 + r, 0);
        t_l = r - ((t_h - 3.0) - s2);
        // u+v = ss*(1+...)
        let u = s_h * t_h;
        let v = s_l * t_h + t_l * ss;
        // 2/(3log2)*(ss+...)
        let p_h = set_low_word(u + v, 0);
        let p_l = v - (p_h - u);
        let z_h = CP_H * p_h;
        let z_l = CP_L * p_h + p_l * CP + DP_L[k as usize];
        // log2(ax) = (ss+..)*2/(3*log2) = n + dp_h + z_h + z_l
        let t = n as f64;
        let t1 = set_low_word(((z_h + z_l) + DP_H[k as usize]) + t, 0);
        let t2 = z_l - (((t1 - t) - DP_H[k as usize]) - z_h);
        (t1, t2)
    };

    // split up y into y1+y2 and compute (y1+y2)*(t1+t2)
    let y1 = set_low_word(y, 0);
    let p_l = (y - y1) * t1 + y * t2;
    let mut p_h = y1 * t1;
    let mut z = p_l + p_h;
    let (j, i) = split_words(z);
    if j >= 0x40900000 {
        // z >= 1024
        if ((j - 0x40900000) | i as i32) != 0 {
            return s * HUGE * HUGE; // overflow
        } else if p_l + OVT > z - p_h {
            return s * HUGE * HUGE; // overflow
        }
    } else if (j & 0x7fffffff) >= 0x4090cc00 {
        // z <= -1075
        if (j.wrapping_sub(0xc090_cc00_u32 as i32) | i as i32) != 0 {
            return s * TINY * TINY; // underflow
        } else if p_l <= z - p_h {
            return s * TINY * TINY; // underflow
        }
    }

    // compute 2**(p_h+p_l)
    let i = j & 0x7fffffff;
    let mut k = (i >> 20) - 0x3ff;
    let mut n = 0i32;
    if i > 0x3fe00000 {
        // if |z| > 0.5, set n = [z+0.5]
        n = j.wrapping_add(0x00100000 >> (k + 1));
        k = ((n & 0x7fffffff) >> 20) - 0x3ff; // new k for n
        let t = set_high_word(ZERO, n & !(0x000fffff >> k));
        n = ((n & 0x000fffff) | 0x00100000) >> (20 - k);
        if j < 0 {
            n = -n;
        }
        p_h -= t;
    }
    let t = set_low_word(p_l + p_h, 0);
    let u = t * LG2_H;
    let v = (p_l - (t - p_h)) * LG2 + t * LG2_L;
    z = u + v;
    let w = v - (z - u);
    let t = z * z;
    let t1 = z - t * (P1 + t * (P2 + t * (P3 + t * (P4 + t * P5))));
    let r = (z * t1) / ((t1 - 2.0) - (w + z * w));
    z = ONE - (r - z);
    let j = get_high_word(z).wrapping_add(((n as u32) << 20) as i32);
    if (j >> 20) <= 0 {
        z = scalbn(z, n); // subnormal output
    } else {
        z = set_high_word(z, j);
    }
    s * z
}

#[inline]
fn split_words(x: f64) -> (i32, u32) {
    (get_high_word(x), get_low_word(x))
}

pub(crate) fn sinh(x: f64) -> f64 {
    const KSINH_OVERFLOW: f64 = 710.4758600739439;
    const TWO_M28: f64 = 3.725290298461914e-9;
    const LOG_MAXD: f64 = 709.7822265625;
    const SHUGE: f64 = 1.0e307;

    let h = if x < 0.0 { -0.5 } else { 0.5 };
    let ax = x.abs();
    if ax < 22.0 {
        if ax < TWO_M28 {
            return x;
        }
        let t = expm1(ax);
        if ax < 1.0 {
            return h * (2.0 * t - t * t / (t + 1.0));
        }
        return h * (t + t / (t + 1.0));
    }
    if ax < LOG_MAXD {
        return h * exp(ax);
    }
    if ax <= KSINH_OVERFLOW {
        let w = exp(0.5 * ax);
        let t = h * w;
        return t * w;
    }
    x * SHUGE
}

pub(crate) fn tanh(x: f64) -> f64 {
    const TINY: f64 = 1.0e-300;
    const ONE: f64 = 1.0;
    const TWO: f64 = 2.0;
    const HUGE: f64 = 1.0e300;

    let jx = get_high_word(x);
    let ix = jx & 0x7FFF_FFFF;

    if ix >= 0x7FF0_0000 {
        return if jx >= 0 {
            ONE / x + ONE
        } else {
            ONE / x - ONE
        };
    }

    let z;
    if ix < 0x4036_0000 {
        if ix < 0x3E30_0000 && HUGE + x > ONE {
            return x;
        }
        if ix >= 0x3FF0_0000 {
            let t = expm1(TWO * x.abs());
            z = ONE - TWO / (t + TWO);
        } else {
            let t = expm1(-TWO * x.abs());
            z = -t / (t + TWO);
        }
    } else {
        z = ONE - TINY;
    }
    if jx >= 0 {
        z
    } else {
        -z
    }
}


#[cfg(test)]
mod node_parity_tests {
    use super::*;

    /// Every value is the EXACT answer Node's V8 prints (`Number.prototype.toString`
    /// of the raw double) for the same call, generated from V8 itself. Comparing bit
    /// patterns pins the fdlibm port's parity with `Math` on Node — the answers
    /// extension code tuned against Node expects. Regenerate the table the same way:
    /// run every `(name, input)` pair through Node and paste its shortest-roundtrip
    /// output (NaN/±∞ spelled `f64::NAN`/`f64::±INFINITY`).
    static EXPECTED: &[(&str, &[(f64, f64)])] = &[
("acos", &[
            (1.00000000000000002e-3, 1.56979632662823),
            (5.00000000000000000e-1, 1.0471975511965979),
            (9.98999999999999999e-1, 0.044725087168733454),
            (1.00000000000000000e+0, 0.0),
            (1.50000000000000000e+0, f64::NAN),
            (2.29999999999999982e+0, f64::NAN),
            (7.25000000000000000e+0, f64::NAN),
            (1.23456000000000003e+2, f64::NAN),
            (1.00000000000000000e+6, f64::NAN),
            (9.99999999999999955e-8, 1.5707962267948967),
            (-5.00000000000000000e-1, 2.0943951023931957),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, f64::NAN),
        ]),
        ("acosh", &[
            (1.00000000000000002e-3, f64::NAN),
            (5.00000000000000000e-1, f64::NAN),
            (9.98999999999999999e-1, f64::NAN),
            (1.00000000000000000e+0, 0.0),
            (1.50000000000000000e+0, 0.9624236501192069),
            (2.29999999999999982e+0, 1.475044781241425),
            (7.25000000000000000e+0, 2.669358110903154),
            (1.23456000000000003e+2, 5.509015594729667),
            (1.00000000000000000e+6, 14.50865773852397),
            (9.99999999999999955e-8, f64::NAN),
            (-5.00000000000000000e-1, f64::NAN),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, 29.63250111613867),
        ]),
        ("asin", &[
            (1.00000000000000002e-3, 0.0010000001666667416),
            (5.00000000000000000e-1, 0.5235987755982989),
            (9.98999999999999999e-1, 1.526071239626163),
            (1.00000000000000000e+0, 1.5707963267948966),
            (1.50000000000000000e+0, f64::NAN),
            (2.29999999999999982e+0, f64::NAN),
            (7.25000000000000000e+0, f64::NAN),
            (1.23456000000000003e+2, f64::NAN),
            (1.00000000000000000e+6, f64::NAN),
            (9.99999999999999955e-8, 1.0000000000000017e-7),
            (-5.00000000000000000e-1, -0.5235987755982989),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, f64::NAN),
        ]),
        ("asinh", &[
            (1.00000000000000002e-3, 0.0009999998333334083),
            (5.00000000000000000e-1, 0.48121182505960347),
            (9.98999999999999999e-1, 0.8806663034322094),
            (1.00000000000000000e+0, 0.881373587019543),
            (1.50000000000000000e+0, 1.1947632172871094),
            (2.29999999999999982e+0, 1.570278543484978),
            (7.25000000000000000e+0, 2.678871313462426),
            (1.23456000000000003e+2, 5.509048400149605),
            (1.00000000000000000e+6, 14.50865773852447),
            (9.99999999999999955e-8, 9.999999999999984e-8),
            (-5.00000000000000000e-1, -0.48121182505960347),
            (-2.29999999999999982e+0, -1.570278543484978),
            (-1.23456000000000003e+2, -5.509048400149605),
            (3.70000000000000000e+12, 29.63250111613867),
        ]),
        ("atan", &[
            (1.00000000000000002e-3, 0.0009999996666668668),
            (5.00000000000000000e-1, 0.4636476090008061),
            (9.98999999999999999e-1, 0.784897913314115),
            (1.00000000000000000e+0, 0.7853981633974483),
            (1.50000000000000000e+0, 0.982793723247329),
            (2.29999999999999982e+0, 1.1606689862534056),
            (7.25000000000000000e+0, 1.433730152484709),
            (1.23456000000000003e+2, 1.5626964520979927),
            (1.00000000000000000e+6, 1.5707953267948966),
            (9.99999999999999955e-8, 9.999999999999966e-8),
            (-5.00000000000000000e-1, -0.4636476090008061),
            (-2.29999999999999982e+0, -1.1606689862534056),
            (-1.23456000000000003e+2, -1.5626964520979927),
            (3.70000000000000000e+12, 1.5707963267946263),
        ]),
        ("atanh", &[
            (1.00000000000000002e-3, 0.0010000003333335333),
            (5.00000000000000000e-1, 0.5493061443340548),
            (9.98999999999999999e-1, 3.8002011672501994),
            (1.00000000000000000e+0, f64::INFINITY),
            (1.50000000000000000e+0, f64::NAN),
            (2.29999999999999982e+0, f64::NAN),
            (7.25000000000000000e+0, f64::NAN),
            (1.23456000000000003e+2, f64::NAN),
            (1.00000000000000000e+6, f64::NAN),
            (9.99999999999999955e-8, 1.0000000000000033e-7),
            (-5.00000000000000000e-1, -0.5493061443340548),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, f64::NAN),
        ]),
        ("cbrt", &[
            (1.00000000000000002e-3, 0.1),
            (5.00000000000000000e-1, 0.7937005259840998),
            (9.98999999999999999e-1, 0.999666555493786),
            (1.00000000000000000e+0, 1.0),
            (1.50000000000000000e+0, 1.1447142425533319),
            (2.29999999999999982e+0, 1.3200061217959125),
            (7.25000000000000000e+0, 1.9354383203138985),
            (1.23456000000000003e+2, 4.979327984674048),
            (1.00000000000000000e+6, 100.0),
            (9.99999999999999955e-8, 0.004641588833612779),
            (-5.00000000000000000e-1, -0.7937005259840998),
            (-2.29999999999999982e+0, -1.3200061217959125),
            (-1.23456000000000003e+2, -4.979327984674048),
            (3.70000000000000000e+12, 15466.803737720355),
        ]),
        ("cos", &[
            (1.00000000000000002e-3, 0.9999995000000417),
            (5.00000000000000000e-1, 0.8775825618903728),
            (9.98999999999999999e-1, 0.5411435065615721),
            (1.00000000000000000e+0, 0.5403023058681398),
            (1.50000000000000000e+0, 0.0707372016677029),
            (2.29999999999999982e+0, -0.666276021279824),
            (7.25000000000000000e+0, 0.5679241732886948),
            (1.23456000000000003e+2, -0.5947139710921574),
            (1.00000000000000000e+6, 0.9367521275331447),
            (9.99999999999999955e-8, 0.999999999999995),
            (-5.00000000000000000e-1, 0.8775825618903728),
            (-2.29999999999999982e+0, -0.666276021279824),
            (-1.23456000000000003e+2, -0.5947139710921574),
            (3.70000000000000000e+12, 0.9967967085624367),
        ]),
        ("cosh", &[
            (1.00000000000000002e-3, 1.0000005000000416),
            (5.00000000000000000e-1, 1.1276259652063807),
            (9.98999999999999999e-1, 1.541906204966115),
            (1.00000000000000000e+0, 1.5430806348152437),
            (1.50000000000000000e+0, 2.352409615243247),
            (2.29999999999999982e+0, 5.037220649268761),
            (7.25000000000000000e+0, 704.0527791895422),
            (1.23456000000000003e+2, 2.066472176389053e+53),
            (1.00000000000000000e+6, f64::INFINITY),
            (9.99999999999999955e-8, 1.000000000000005),
            (-5.00000000000000000e-1, 1.1276259652063807),
            (-2.29999999999999982e+0, 5.037220649268761),
            (-1.23456000000000003e+2, 2.066472176389053e+53),
            (3.70000000000000000e+12, f64::INFINITY),
        ]),
        ("exp", &[
            (1.00000000000000002e-3, 1.0010005001667084),
            (5.00000000000000000e-1, 1.6487212707001282),
            (9.98999999999999999e-1, 2.715564905318567),
            (1.00000000000000000e+0, 2.718281828459045),
            (1.50000000000000000e+0, 4.4816890703380645),
            (2.29999999999999982e+0, 9.974182454814718),
            (7.25000000000000000e+0, 1408.1048482046956),
            (1.23456000000000003e+2, 4.132944352778106e+53),
            (1.00000000000000000e+6, f64::INFINITY),
            (9.99999999999999955e-8, 1.000000100000005),
            (-5.00000000000000000e-1, 0.6065306597126334),
            (-2.29999999999999982e+0, 0.10025884372280375),
            (-1.23456000000000003e+2, 2.4195825412645934e-54),
            (3.70000000000000000e+12, f64::INFINITY),
        ]),
        ("log", &[
            (1.00000000000000002e-3, -6.907755278982137),
            (5.00000000000000000e-1, -0.6931471805599453),
            (9.98999999999999999e-1, -0.0010005003335835344),
            (1.00000000000000000e+0, 0.0),
            (1.50000000000000000e+0, 0.4054651081081644),
            (2.29999999999999982e+0, 0.832909122935104),
            (7.25000000000000000e+0, 1.9810014688665833),
            (1.23456000000000003e+2, 4.815884817283264),
            (1.00000000000000000e+6, 13.815510557964274),
            (9.99999999999999955e-8, -16.11809565095832),
            (-5.00000000000000000e-1, f64::NAN),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, 28.939353935578726),
        ]),
        ("log1p", &[
            (1.00000000000000002e-3, 0.0009995003330835331),
            (5.00000000000000000e-1, 0.4054651081081644),
            (9.98999999999999999e-1, 0.692647055518263),
            (1.00000000000000000e+0, 0.6931471805599453),
            (1.50000000000000000e+0, 0.9162907318741551),
            (2.29999999999999982e+0, 1.1939224684724346),
            (7.25000000000000000e+0, 2.1102132003465894),
            (1.23456000000000003e+2, 4.823952239784821),
            (1.00000000000000000e+6, 13.815511557963774),
            (9.99999999999999955e-8, 9.999999500000033e-8),
            (-5.00000000000000000e-1, -0.6931471805599453),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, 28.939353935578996),
        ]),
        ("log10", &[
            (1.00000000000000002e-3, -3.0),
            (5.00000000000000000e-1, -0.3010299956639812),
            (9.98999999999999999e-1, -0.0004345117740176917),
            (1.00000000000000000e+0, 0.0),
            (1.50000000000000000e+0, 0.17609125905568124),
            (2.29999999999999982e+0, 0.36172783601759284),
            (7.25000000000000000e+0, 0.8603380065709937),
            (1.23456000000000003e+2, 2.0915122016277716),
            (1.00000000000000000e+6, 6.0),
            (9.99999999999999955e-8, -7.0),
            (-5.00000000000000000e-1, f64::NAN),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, 12.568201724066995),
        ]),
        ("log2", &[
            (1.00000000000000002e-3, -9.965784284662087),
            (5.00000000000000000e-1, -1.0),
            (9.98999999999999999e-1, -0.0014434168696687186),
            (1.00000000000000000e+0, 0.0),
            (1.50000000000000000e+0, 0.5849625007211562),
            (2.29999999999999982e+0, 1.2016338611696504),
            (7.25000000000000000e+0, 2.8579809951275723),
            (1.23456000000000003e+2, 6.947853143387016),
            (1.00000000000000000e+6, 19.931568569324174),
            (9.99999999999999955e-8, -23.253496664211536),
            (-5.00000000000000000e-1, f64::NAN),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, 41.75066240938994),
        ]),
        ("sin", &[
            (1.00000000000000002e-3, 0.0009999998333333417),
            (5.00000000000000000e-1, 0.479425538604203),
            (9.98999999999999999e-1, 0.8409302618566215),
            (1.00000000000000000e+0, 0.8414709848078965),
            (1.50000000000000000e+0, 0.9974949866040544),
            (2.29999999999999982e+0, 0.7457052121767203),
            (7.25000000000000000e+0, 0.8230808790115055),
            (1.23456000000000003e+2, -0.8039373685728239),
            (1.00000000000000000e+6, -0.34999350217129294),
            (9.99999999999999955e-8, 9.999999999999982e-8),
            (-5.00000000000000000e-1, -0.479425538604203),
            (-2.29999999999999982e+0, -0.7457052121767203),
            (-1.23456000000000003e+2, 0.8039373685728239),
            (3.70000000000000000e+12, 0.07997700794036071),
        ]),
        ("sinh", &[
            (1.00000000000000002e-3, 0.001000000166666675),
            (5.00000000000000000e-1, 0.5210953054937474),
            (9.98999999999999999e-1, 1.1736587003524517),
            (1.00000000000000000e+0, 1.1752011936438014),
            (1.50000000000000000e+0, 2.1292794550948173),
            (2.29999999999999982e+0, 4.936961805545957),
            (7.25000000000000000e+0, 704.0520690151534),
            (1.23456000000000003e+2, 2.066472176389053e+53),
            (1.00000000000000000e+6, f64::INFINITY),
            (9.99999999999999955e-8, 1.0000000000000015e-7),
            (-5.00000000000000000e-1, -0.5210953054937474),
            (-2.29999999999999982e+0, -4.936961805545957),
            (-1.23456000000000003e+2, -2.066472176389053e+53),
            (3.70000000000000000e+12, f64::INFINITY),
        ]),
        ("tan", &[
            (1.00000000000000002e-3, 0.0010000003333334668),
            (5.00000000000000000e-1, 0.5463024898437905),
            (9.98999999999999999e-1, 1.5539875313295277),
            (1.00000000000000000e+0, 1.5574077246549023),
            (1.50000000000000000e+0, 14.101419947171719),
            (2.29999999999999982e+0, -1.1192136417341325),
            (7.25000000000000000e+0, 1.4492795301268255),
            (1.23456000000000003e+2, 1.3518050821917635),
            (1.00000000000000000e+6, -0.373624453987599),
            (9.99999999999999955e-8, 1.0000000000000033e-7),
            (-5.00000000000000000e-1, -0.5463024898437905),
            (-2.29999999999999982e+0, 1.1192136417341325),
            (-1.23456000000000003e+2, -1.3518050821917635),
            (3.70000000000000000e+12, 0.08023402089248688),
        ]),
        ("tanh", &[
            (1.00000000000000002e-3, 0.0009999996666668),
            (5.00000000000000000e-1, 0.46211715726000974),
            (9.98999999999999999e-1, 0.76117386166057),
            (1.00000000000000000e+0, 0.7615941559557649),
            (1.50000000000000000e+0, 0.9051482536448664),
            (2.29999999999999982e+0, 0.9800963962661914),
            (7.25000000000000000e+0, 0.9999989913051835),
            (1.23456000000000003e+2, 1.0),
            (1.00000000000000000e+6, 1.0),
            (9.99999999999999955e-8, 9.999999999999965e-8),
            (-5.00000000000000000e-1, -0.46211715726000974),
            (-2.29999999999999982e+0, -0.9800963962661914),
            (-1.23456000000000003e+2, -1.0),
            (3.70000000000000000e+12, 1.0),
        ]),
        ("atan2", &[
            (1.00000000000000002e-3, 0.0006666665679012609),
            (5.00000000000000000e-1, 0.3217505543966422),
            (9.98999999999999999e-1, 0.5875409230632876),
            (1.00000000000000000e+0, 0.5880026035475675),
            (1.50000000000000000e+0, 0.7853981633974483),
            (2.29999999999999982e+0, 0.992894389832651),
            (7.25000000000000000e+0, 1.366778347202348),
            (1.23456000000000003e+2, 1.5586468468640515),
            (1.00000000000000000e+6, 1.5707948267948966),
            (9.99999999999999955e-8, 6.666666666666658e-8),
            (-5.00000000000000000e-1, -0.3217505543966422),
            (-2.29999999999999982e+0, -0.992894389832651),
            (-1.23456000000000003e+2, -1.5586468468640515),
            (3.70000000000000000e+12, 1.570796326794491),
        ]),
        ("pow", &[
            (1.00000000000000002e-3, 7.014552984199715e-9),
            (5.00000000000000000e-1, 0.15198491039788714),
            (9.98999999999999999e-1, 0.9972843342031742),
            (1.00000000000000000e+0, 1.0),
            (1.50000000000000000e+0, 3.0103434156713202),
            (2.29999999999999982e+0, 9.620026276681061),
            (7.25000000000000000e+0, 217.97099258073945),
            (1.23456000000000003e+2, 483871.6349010599),
            (1.00000000000000000e+6, 20323570109362210.0),
            (9.99999999999999955e-8, 9.418895965228417e-20),
            (-5.00000000000000000e-1, f64::NAN),
            (-2.29999999999999982e+0, f64::NAN),
            (-1.23456000000000003e+2, f64::NAN),
            (3.70000000000000000e+12, 1.4466793621789403e+34),
        ]),
    ];

    #[test]
    fn answers_match_node_bit_for_bit() {
        let fns: Vec<(&str, Box<dyn Fn(f64) -> f64>)> = vec![

        ("acos", Box::new(|x| super::acos(x))),
        ("acosh", Box::new(|x| super::acosh(x))),
        ("asin", Box::new(|x| super::asin(x))),
        ("asinh", Box::new(|x| super::asinh(x))),
        ("atan", Box::new(|x| super::atan(x))),
        ("atanh", Box::new(|x| super::atanh(x))),
        ("atan2", Box::new(|x| super::atan2(x, 1.5))),
        ("cbrt", Box::new(|x| super::cbrt(x))),
        ("cos", Box::new(|x| super::cos(x))),
        ("cosh", Box::new(|x| super::cosh(x))),
        ("exp", Box::new(|x| super::exp(x))),
        ("log", Box::new(|x| super::log(x))),
        ("log1p", Box::new(|x| super::log1p(x))),
        ("log10", Box::new(|x| super::log10(x))),
        ("log2", Box::new(|x| super::log2(x))),
        ("pow", Box::new(|x| super::pow(x, 2.718))),
        ("sin", Box::new(|x| super::sin(x))),
        ("sinh", Box::new(|x| super::sinh(x))),
        ("tan", Box::new(|x| super::tan(x))),
        ("tanh", Box::new(|x| super::tanh(x))),
        ];
        let mut checked = 0usize;
        for (name, rows) in EXPECTED {
            let f = &fns
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("no function wired for {name}"))
                .1;
            for (x, want) in rows.iter() {
                let got = f(*x);
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "{name}({x}): got {got} (0x{:016x}), node answers {want} (0x{:016x})",
                    got.to_bits(),
                    want.to_bits(),
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 280);
    }
}
