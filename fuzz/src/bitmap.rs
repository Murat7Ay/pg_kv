//! Bitmaps against a `Vec<bool>` and a direct reading of Redis' SETBIT,
//! GETBIT, BITCOUNT and BITPOS rules.

use crate::core_bitmap as bm;
use crate::Input;

struct Model {
    bits: Vec<bool>,
    /// Bytes up to the highest one written.
    len: usize,
}

/// Redis' range rule, written independently of the core: negative indexes
/// count from the end, then clamp to [0, n - 1]; None if empty.
fn redis_range(start: i64, end: i64, n: i64) -> Option<(i64, i64)> {
    if n == 0 {
        return None;
    }
    let s = if start < 0 { (start as i128 + n as i128).max(0) as i64 } else { start };
    let e = if end < 0 { (end as i128 + n as i128).max(0) as i64 } else { end.min(n - 1) };
    (s <= e && s < n).then_some((s, e))
}

impl Model {
    fn bitcount(&self, start: i64, end: i64, bits: bool) -> u64 {
        let unit = if bits { 1 } else { 8 };
        match redis_range(start, end, (self.len * 8 / unit) as i64) {
            None => 0,
            Some((s, e)) => {
                let (s, e) = (s as usize * unit, e as usize * unit + unit - 1);
                self.bits[s..=e].iter().filter(|&&b| b).count() as u64
            }
        }
    }

    fn bitpos(&self, bit: bool, start: i64, end: Option<i64>, bits: bool) -> i64 {
        let unit = if bits { 1 } else { 8 };
        match redis_range(start, end.unwrap_or(-1), (self.len * 8 / unit) as i64) {
            None => -1,
            Some((s, e)) => {
                let (s, e) = (s as usize * unit, e as usize * unit + unit - 1);
                match (s..=e).find(|&i| self.bits[i] == bit) {
                    Some(i) => i as i64,
                    None if !bit && end.is_none() => e as i64 + 1,
                    None => -1,
                }
            }
        }
    }
}

/// A range index: mostly small (inside or just past the bitmap, either sign),
/// sometimes extreme.
fn index(inp: &mut Input, data_bytes: usize) -> i64 {
    let n = (data_bytes * 8) as i64;
    match inp.u8() % 8 {
        0 => i64::MIN,
        1 => i64::MAX,
        2 => inp.u64() as i64,
        _ => inp.range(0, 4 * n as u64) as i64 - 2 * n,
    }
}

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    let data_bytes = inp.range(1, 64) as usize;
    let cap = bm::capacity_bits(data_bytes);
    // Leave slack after the data: nothing may touch it.
    let mut block = vec![0u8; bm::HEADER + data_bytes + 8];
    bm::init(&mut block);
    let mut m = Model { bits: vec![false; data_bytes * 8], len: 0 };
    for _ in 0..256 {
        if inp.is_empty() {
            break;
        }
        match inp.u8() % 4 {
            0 => {
                let off = inp.range(0, cap - 1);
                let v = inp.u8() & 1 == 1;
                let old = bm::setbit(&mut block, data_bytes, off, v);
                assert_eq!(old, m.bits[off as usize], "setbit({off}) returned the wrong old bit");
                m.bits[off as usize] = v;
                m.len = m.len.max(off as usize / 8 + 1);
            }
            1 => {
                let off = if inp.u8() & 1 == 0 { inp.range(0, cap + 64) } else { inp.u64() };
                let want = off < cap && m.bits[off as usize];
                assert_eq!(bm::getbit(&block, off), want, "getbit({off})");
            }
            2 => {
                let (s, e, bits) = (index(&mut inp, data_bytes), index(&mut inp, data_bytes), inp.u8() & 1 == 1);
                assert_eq!(bm::bitcount(&block, s, e, bits), m.bitcount(s, e, bits), "bitcount({s}, {e}, bits {bits})");
            }
            _ => {
                let bit = inp.u8() & 1 == 1;
                let s = index(&mut inp, data_bytes);
                let e = if inp.u8() & 1 == 0 { None } else { Some(index(&mut inp, data_bytes)) };
                let bits = inp.u8() & 1 == 1;
                assert_eq!(
                    bm::bitpos(&block, bit, s, e, bits),
                    m.bitpos(bit, s, e, bits),
                    "bitpos({bit}, {s}, {e:?}, bits {bits})"
                );
            }
        }
        assert_eq!(bm::header(&block).len, m.len as u64, "length");
        bm::check(&block, data_bytes).unwrap_or_else(|e| panic!("check: {e}"));
        assert!(block[bm::HEADER + data_bytes..].iter().all(|&b| b == 0), "wrote past the data");
    }
}
