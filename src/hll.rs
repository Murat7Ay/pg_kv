//! HyperLogLog (decision D6): precision p = 14, 16 384 dense 6-bit registers
//! packed into 12 288 bytes, standard error 1.04 / sqrt(16384) ≈ 0.81 %.
//!
//! Elements are hashed with SipHash-1-3 under a fixed key, so estimates are
//! reproducible across restarts and servers (a sketch is not a lookup
//! structure, so the per-start seed of the key table is not needed here).
//! The estimate uses Ertl's improved estimator ("New cardinality estimation
//! algorithms for HyperLogLog sketches", 2017), as Redis does, which needs no
//! empirical bias tables and is accurate from 0 to well past 2^40.
//!
//! The registers live in a block of the HLL region (`region.rs`); this module
//! only works on a register byte slice.

use std::hash::Hasher;

pub const P: u32 = 14;
pub const REGISTERS: usize = 1 << P;
/// Bits of the hash left after the register index.
const Q: u32 = 64 - P;
pub const BYTES: usize = REGISTERS * 6 / 8;
/// Fixed SipHash key for sketches (any constant works; changing it changes
/// every estimate's rounding, never its accuracy).
pub const SKETCH_KEY: (u64, u64) = (0x7067_6b76_6869_6c6c, 0x736b_6574_6368_3031);

pub fn hash(element: &[u8]) -> u64 {
    let mut h = siphasher::sip::SipHasher13::new_with_keys(SKETCH_KEY.0, SKETCH_KEY.1);
    h.write(element);
    h.finish()
}

/// (register index, rank): rank is 1 + the number of trailing zero bits of
/// the remaining Q bits, at most Q + 1 = 51, which fits 6 bits.
pub fn index_rank(h: u64) -> (usize, u8) {
    let index = (h & (REGISTERS as u64 - 1)) as usize;
    let rest = (h >> P) | (1u64 << Q);
    (index, rest.trailing_zeros() as u8 + 1)
}

pub fn get(regs: &[u8], r: usize) -> u8 {
    let bit = r * 6;
    let (i, s) = (bit / 8, bit % 8);
    let mut v = (regs[i] >> s) as u16;
    if s > 2 {
        v |= (regs[i + 1] as u16) << (8 - s);
    }
    (v & 63) as u8
}

pub fn set(regs: &mut [u8], r: usize, val: u8) {
    let bit = r * 6;
    let (i, s) = (bit / 8, bit % 8);
    let val = (val & 63) as u16;
    let mut word = regs[i] as u16 | if s > 2 { (regs[i + 1] as u16) << 8 } else { 0 };
    word = (word & !(63u16 << s)) | (val << s);
    regs[i] = word as u8;
    if s > 2 {
        regs[i + 1] = (word >> 8) as u8;
    }
}

/// Adds one element; returns true if a register changed (the estimate may
/// have changed), like Redis' PFADD.
pub fn add(regs: &mut [u8], element: &[u8]) -> bool {
    let (r, rank) = index_rank(hash(element));
    if rank > get(regs, r) {
        set(regs, r, rank);
        true
    } else {
        false
    }
}

/// Unpacks into one byte per register.
#[cfg(test)]
pub fn unpack(regs: &[u8], out: &mut [u8; REGISTERS]) {
    for (r, o) in out.iter_mut().enumerate() {
        *o = get(regs, r);
    }
}

/// Register-wise maximum of `regs` into `acc` (union of the two sets).
pub fn merge_into(acc: &mut [u8; REGISTERS], regs: &[u8]) {
    for (r, a) in acc.iter_mut().enumerate() {
        *a = (*a).max(get(regs, r));
    }
}

/// Register-wise maximum of `acc` into the packed registers `regs`.
pub fn merge_packed(acc: &[u8; REGISTERS], regs: &mut [u8]) {
    for (r, &v) in acc.iter().enumerate() {
        if v > get(regs, r) {
            set(regs, r, v);
        }
    }
}

/// Every register holds a possible rank (at most Q + 1); `kv.verify()`.
pub fn check(regs: &[u8]) -> Result<(), String> {
    if regs.len() < BYTES {
        return Err(format!("block is {} bytes, {BYTES} needed", regs.len()));
    }
    for r in 0..REGISTERS {
        let v = get(regs, r);
        if v > Q as u8 + 1 {
            return Err(format!(
                "register {r} holds {v}, more than the largest rank {}",
                Q + 1
            ));
        }
    }
    Ok(())
}

fn tau(mut x: f64) -> f64 {
    if x == 0.0 || x == 1.0 {
        return 0.0;
    }
    let (mut y, mut z) = (1.0, 1.0 - x);
    loop {
        x = x.sqrt();
        let z_prev = z;
        y *= 0.5;
        z -= (1.0 - x).powi(2) * y;
        if z_prev == z {
            return z / 3.0;
        }
    }
}

fn sigma(mut x: f64) -> f64 {
    if x == 1.0 {
        return f64::INFINITY;
    }
    let (mut y, mut z) = (1.0, x);
    loop {
        x *= x;
        let z_prev = z;
        z += x * y;
        y += y;
        if z_prev == z {
            return z;
        }
    }
}

/// Cardinality estimate from one byte per register (Ertl's estimator).
pub fn estimate(regs: &[u8; REGISTERS]) -> u64 {
    let mut hist = [0u32; Q as usize + 2];
    for &v in regs.iter() {
        hist[(v as usize).min(Q as usize + 1)] += 1;
    }
    let m = REGISTERS as f64;
    let mut z = m * tau((m - hist[Q as usize + 1] as f64) / m);
    for k in (1..=Q as usize).rev() {
        z += hist[k] as f64;
        z *= 0.5;
    }
    z += m * sigma(hist[0] as f64 / m);
    let alpha_inf = 0.5 / std::f64::consts::LN_2;
    (alpha_inf * m * m / z).round() as u64
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn registers_pack_and_unpack() {
        let mut regs = vec![0u8; BYTES];
        for r in 0..REGISTERS {
            set(&mut regs, r, (r % 52) as u8);
        }
        for r in 0..REGISTERS {
            assert_eq!(get(&regs, r), (r % 52) as u8, "register {r}");
        }
        assert!(check(&regs).is_ok());
        set(&mut regs, REGISTERS - 1, 63);
        assert!(check(&regs).is_err(), "63 is not a possible rank");
        assert_eq!(get(&regs, REGISTERS - 1), 63);
        assert_eq!(
            get(&regs, REGISTERS - 2),
            ((REGISTERS - 2) % 52) as u8,
            "neighbour untouched"
        );
    }

    #[test]
    fn merge_is_the_union() {
        let (mut a, mut b, mut both) = (vec![0u8; BYTES], vec![0u8; BYTES], vec![0u8; BYTES]);
        for n in 0..5000 {
            let e = format!("m{n}");
            if n % 2 == 0 {
                add(&mut a, e.as_bytes());
            } else {
                add(&mut b, e.as_bytes());
            }
            add(&mut both, e.as_bytes());
        }
        let mut acc = [0u8; REGISTERS];
        merge_into(&mut acc, &b);
        merge_packed(&acc, &mut a);
        assert_eq!(a, both);
    }

    #[test]
    fn estimates_are_within_four_standard_errors() {
        let mut regs = vec![0u8; BYTES];
        let mut acc = [0u8; REGISTERS];
        let mut n = 0u64;
        for target in [0u64, 1, 10, 100, 1_000, 10_000, 100_000, 1_000_000] {
            while n < target {
                add(&mut regs, format!("e{n}").as_bytes());
                n += 1;
            }
            unpack(&regs, &mut acc);
            let e = estimate(&acc) as f64;
            let err = if n == 0 {
                e
            } else {
                (e - n as f64).abs() / n as f64
            };
            assert!(
                err <= 0.0325 || (n < 100 && (e - n as f64).abs() <= 1.0),
                "n={n} estimate={e}"
            );
        }
    }
}
