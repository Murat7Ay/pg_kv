//! Bloom filters (`kv.bf_*`), in blocks of the Bloom region (`region.rs`).
//!
//! A filter is sized by `kv.bf_reserve(key, error_rate, capacity)`: m bits and
//! k hash functions from the standard formulas, m = -n ln p / (ln 2)^2 and
//! k = round(m / n * ln 2). Every filter of the region gets one block of
//! `pg_kv.bloom_filter_bytes`; a reservation that needs more bits than a block
//! holds fails with 54000 instead of silently giving a worse error rate.
//!
//! Filters do not scale (Redis' NONSCALING): adding a new item to a filter
//! already holding `capacity` items fails with 54000, so the configured error
//! rate is a guarantee. Bit positions use double hashing (Kirsch and
//! Mitzenmacher) over a 128-bit SipHash-1-3 of the item with a fixed key, so a
//! filter's contents do not depend on the server it was built on.

use std::hash::Hasher;

/// Block header; the bit array follows it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BloomHeader {
    pub magic: u32,
    /// Hash functions per item.
    pub hashes: u32,
    /// Bits in the array.
    pub bits: u64,
    /// Items the filter was reserved for.
    pub capacity: u64,
    /// Items added (each counted once: an add that set no new bit is a repeat).
    pub items: u64,
    /// Requested false-positive rate.
    pub error_rate: f64,
}

pub const MAGIC: u32 = 0x626c_6f6d; // "blom"
pub const HEADER: usize = std::mem::size_of::<BloomHeader>();
const KEY: (u64, u64) = (0x7067_6b76_626c_6f6f, 0x6d66_696c_7465_7231);
pub const DEFAULT_ERROR_RATE: f64 = 0.01;

/// (bits, hashes) for `capacity` items at `error_rate`.
pub fn dimensions(error_rate: f64, capacity: u64) -> (u64, u32) {
    let ln2 = std::f64::consts::LN_2;
    let bits = (-(capacity as f64) * error_rate.ln() / (ln2 * ln2)).ceil().max(8.0) as u64;
    let hashes = ((bits as f64 / capacity as f64) * ln2).round().clamp(1.0, 32.0) as u32;
    (bits, hashes)
}

/// Bytes a filter for `capacity` items at `error_rate` needs, header included.
pub fn needed_bytes(error_rate: f64, capacity: u64) -> u64 {
    HEADER as u64 + dimensions(error_rate, capacity).0.div_ceil(8)
}

/// The largest capacity whose filter fits `block_bytes` at `error_rate`
/// (0 if not even one item fits).
pub fn max_capacity(error_rate: f64, block_bytes: usize) -> u64 {
    let ln2 = std::f64::consts::LN_2;
    let bits = (block_bytes.saturating_sub(HEADER) * 8) as f64;
    let mut n = (bits * ln2 * ln2 / -error_rate.ln()).floor().max(0.0) as u64;
    // The float estimate can be off by one either way: settle it exactly.
    while n > 0 && needed_bytes(error_rate, n) > block_bytes as u64 {
        n -= 1;
    }
    while needed_bytes(error_rate, n + 1) <= block_bytes as u64 {
        n += 1;
    }
    n
}

pub fn header(block: &[u8]) -> BloomHeader {
    unsafe { std::ptr::read_unaligned(block.as_ptr().cast()) }
}

fn write_header(block: &mut [u8], h: BloomHeader) {
    unsafe { std::ptr::write_unaligned(block.as_mut_ptr().cast(), h) }
}

/// Initializes a zeroed block as an empty filter. The caller checked that the
/// bit array fits.
pub fn init(block: &mut [u8], error_rate: f64, capacity: u64) {
    let (bits, hashes) = dimensions(error_rate, capacity);
    debug_assert!(HEADER + bits.div_ceil(8) as usize <= block.len());
    write_header(block, BloomHeader { magic: MAGIC, hashes, bits, capacity, items: 0, error_rate });
}

fn positions(h: &BloomHeader, item: &[u8]) -> impl Iterator<Item = u64> {
    let mut s = siphasher::sip128::SipHasher13::new_with_keys(KEY.0, KEY.1);
    s.write(item);
    let h128 = siphasher::sip128::Hasher128::finish128(&s);
    let (a, b) = (h128.h1, h128.h2 | 1);
    let bits = h.bits;
    (0..h.hashes as u64).map(move |i| a.wrapping_add(i.wrapping_mul(b)) % bits)
}

pub fn contains(block: &[u8], item: &[u8]) -> bool {
    let h = header(block);
    let arr = &block[HEADER..];
    positions(&h, item).all(|p| arr[(p / 8) as usize] & (1 << (p % 8)) != 0)
}

/// Outcome of an add.
#[derive(Debug, PartialEq, Eq)]
pub enum Added {
    /// The item was (probably) there already; nothing changed.
    Present,
    /// New bits were set.
    New,
    /// The item is new but the filter holds `capacity` items: nothing changed.
    Full,
}

pub fn add(block: &mut [u8], item: &[u8]) -> Added {
    let mut h = header(block);
    if contains(block, item) {
        return Added::Present;
    }
    if h.items >= h.capacity {
        return Added::Full;
    }
    let ps: Vec<u64> = positions(&h, item).collect();
    let arr = &mut block[HEADER..];
    for p in ps {
        arr[(p / 8) as usize] |= 1 << (p % 8);
    }
    h.items += 1;
    write_header(block, h);
    Added::New
}

/// Header sane and the bit array inside the block; `kv.verify()`.
pub fn check(block: &[u8]) -> Result<(), String> {
    let h = header(block);
    if h.magic != MAGIC {
        return Err(format!("bad magic {:#x}", h.magic));
    }
    if h.hashes == 0 || h.bits == 0 || HEADER as u64 + h.bits.div_ceil(8) > block.len() as u64 {
        return Err(format!("{} bits / {} hashes do not fit a {} B block", h.bits, h.hashes, block.len()));
    }
    if h.items > h.capacity || !(h.error_rate > 0.0 && h.error_rate < 1.0) {
        return Err(format!("{} items for capacity {}, error rate {}", h.items, h.capacity, h.error_rate));
    }
    // No bit beyond `bits` is set.
    let arr = &block[HEADER..];
    let last = h.bits.div_ceil(8) as usize;
    if arr[last..].iter().any(|&b| b != 0) || (h.bits % 8 != 0 && arr[last - 1] >> (h.bits % 8) != 0) {
        return Err("bits set beyond the array".into());
    }
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn max_capacity_is_exact() {
        for block in [64usize, 100, 4096, 16384, 1 << 20] {
            for p in [0.5, 0.1, 0.01, 0.001, 1e-6] {
                let n = max_capacity(p, block);
                assert!(n == 0 || needed_bytes(p, n) <= block as u64, "{block} {p} {n}");
                assert!(needed_bytes(p, n + 1) > block as u64, "{block} {p} {n}");
            }
        }
    }

    #[test]
    fn no_false_negatives_and_bounded_false_positives() {
        let cap = 10_000u64;
        let (bits, _) = dimensions(0.01, cap);
        let mut block = vec![0u8; HEADER + bits.div_ceil(8) as usize];
        init(&mut block, 0.01, cap);
        for i in 0..cap {
            // A new item can look present (a false positive at insert time).
            assert_ne!(add(&mut block, format!("in{i}").as_bytes()), Added::Full);
        }
        for i in 0..cap {
            assert!(contains(&block, format!("in{i}").as_bytes()));
        }
        let fp = (0..100_000).filter(|i| contains(&block, format!("out{i}").as_bytes())).count();
        assert!(fp < 1500, "false positive rate {fp}/100000 for 1 %");
        assert!(check(&block).is_ok());
        // Fill to capacity: then a new item is refused and changes nothing.
        let mut i = 0;
        while header(&block).items < cap {
            add(&mut block, format!("fill{i}").as_bytes());
            i += 1;
        }
        let before = block.clone();
        let fresh = (0..).map(|j| format!("fresh{j}")).find(|s| !contains(&block, s.as_bytes())).unwrap_or_default();
        assert_eq!(add(&mut block, fresh.as_bytes()), Added::Full);
        assert_eq!(block, before);
    }
}
