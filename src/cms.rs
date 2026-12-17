//! Count-Min sketches (`kv.cms_*`), in blocks of the Count-Min region
//! (`region.rs`).
//!
//! A sketch is `depth` rows of `width` 32-bit counters (Cormode and
//! Muthukrishnan, 2005). An item increments one counter per row; its estimate
//! is the smallest of its counters, never below the true count and, with
//! probability `1 - delta`, at most `epsilon x total` above it for
//! `width = ceil(2 / epsilon)`, `depth = ceil(log2(1 / delta))` (the sizing
//! Redis' CMS.INITBYPROB uses). Row positions use double hashing over a 128-bit
//! SipHash-1-3 of the item with a fixed key, so a sketch's contents do not
//! depend on the server it was built on.
//!
//! Counters do not wrap: an increment that would take any of the item's
//! counters past `u32::MAX` is refused (22003) before anything is written.

use std::hash::Hasher;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CmsHeader {
    pub magic: u32,
    /// Counters per row.
    pub width: u32,
    /// Rows.
    pub depth: u32,
    pub reserved: u32,
    /// Sum of all increments.
    pub count: u64,
}

pub const MAGIC: u32 = 0x636d_736b; // "cmsk"
pub const HEADER: usize = std::mem::size_of::<CmsHeader>();
const KEY: (u64, u64) = (0x7067_6b76_636d_736b, 0x636f_756e_746d_696e);

/// Bytes a `width` x `depth` sketch needs, header included.
pub fn needed_bytes(width: u64, depth: u64) -> u64 {
    (HEADER as u64).saturating_add(width.saturating_mul(depth).saturating_mul(4))
}

/// (width, depth) for an overestimate of at most `error` x total with
/// probability `1 - probability` (Redis' CMS.INITBYPROB).
pub fn dimensions(error: f64, probability: f64) -> (u64, u64) {
    let width = (2.0 / error).ceil();
    let depth = (probability.ln() / 0.5f64.ln()).ceil().max(1.0);
    (width.min(u64::MAX as f64) as u64, depth.min(u64::MAX as f64) as u64)
}

pub fn header(block: &[u8]) -> CmsHeader {
    unsafe { std::ptr::read_unaligned(block.as_ptr().cast()) }
}

fn write_header(block: &mut [u8], h: CmsHeader) {
    unsafe { std::ptr::write_unaligned(block.as_mut_ptr().cast(), h) }
}

/// Initializes a zeroed block as an empty sketch. The caller checked that it fits.
pub fn init(block: &mut [u8], width: u32, depth: u32) {
    debug_assert!(needed_bytes(width as u64, depth as u64) <= block.len() as u64);
    write_header(block, CmsHeader { magic: MAGIC, width, depth, reserved: 0, count: 0 });
}

fn counter(block: &[u8], i: usize) -> u32 {
    let o = HEADER + i * 4;
    u32::from_le_bytes([block[o], block[o + 1], block[o + 2], block[o + 3]])
}

fn set_counter(block: &mut [u8], i: usize, v: u32) {
    let o = HEADER + i * 4;
    block[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// The item's counter in each row, as indexes into the counter array.
fn cells(h: &CmsHeader, item: &[u8]) -> impl Iterator<Item = usize> {
    let mut s = siphasher::sip128::SipHasher13::new_with_keys(KEY.0, KEY.1);
    s.write(item);
    let h128 = siphasher::sip128::Hasher128::finish128(&s);
    let (a, b) = (h128.h1, h128.h2 | 1);
    let (w, d) = (h.width as u64, h.depth as u64);
    (0..d).map(move |r| (r * w + a.wrapping_add(r.wrapping_mul(b)) % w) as usize)
}

/// The item's estimate: the smallest of its counters.
pub fn query(block: &[u8], item: &[u8]) -> u32 {
    let h = header(block);
    cells(&h, item).map(|c| counter(block, c)).min().unwrap_or(0)
}

/// Adds `by` to the item's counters and returns its new estimate; None (and
/// no change) if a counter would pass `u32::MAX`.
pub fn incr(block: &mut [u8], item: &[u8], by: u32) -> Option<u32> {
    let h = header(block);
    let mut min = u32::MAX;
    for c in cells(&h, item) {
        min = min.min(counter(block, c).checked_add(by)?);
    }
    let count = h.count.checked_add(by as u64)?;
    for c in cells(&h, item) {
        let v = counter(block, c) + by;
        set_counter(block, c, v);
    }
    write_header(block, CmsHeader { count, ..h });
    Some(min)
}

/// Header sane, the counters inside the block and every row summing to the
/// total count; `kv.verify()`.
pub fn check(block: &[u8]) -> Result<(), String> {
    let h = header(block);
    if h.magic != MAGIC {
        return Err(format!("bad magic {:#x}", h.magic));
    }
    if h.width == 0 || h.depth == 0 || needed_bytes(h.width as u64, h.depth as u64) > block.len() as u64 {
        return Err(format!("{} x {} counters do not fit a {} B block", h.width, h.depth, block.len()));
    }
    let w = h.width as usize;
    for r in 0..h.depth as usize {
        let sum: u64 = (0..w).map(|i| counter(block, r * w + i) as u64).sum();
        if sum != h.count {
            return Err(format!("row {r} sums to {sum}, header count is {}", h.count));
        }
    }
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    fn sketch(width: u32, depth: u32) -> Vec<u8> {
        let mut b = vec![0u8; needed_bytes(width as u64, depth as u64) as usize];
        init(&mut b, width, depth);
        b
    }

    #[test]
    fn never_underestimates_and_stays_within_the_bound() {
        let (w, d) = dimensions(0.001, 0.01);
        assert_eq!((w, d), (2000, 7));
        let mut b = sketch(w as u32, d as u32);
        let mut truth = std::collections::HashMap::new();
        let mut total = 0u64;
        for i in 0..20_000u32 {
            // A skewed stream: item k appears about 1/k as often.
            let k = 1 + (i.wrapping_mul(2_654_435_761) % 1000) % (1 + i % 50);
            let by = 1 + i % 3;
            incr(&mut b, format!("k{k}").as_bytes(), by).unwrap();
            *truth.entry(k).or_insert(0u64) += by as u64;
            total += by as u64;
        }
        assert_eq!(header(&b).count, total);
        let bound = (0.001 * total as f64).ceil() as u64;
        let mut over = 0;
        for (k, &t) in &truth {
            let e = query(&b, format!("k{k}").as_bytes()) as u64;
            assert!(e >= t, "underestimate for k{k}: {e} < {t}");
            if e - t > bound {
                over += 1;
            }
        }
        assert!(over * 100 <= truth.len(), "{over} of {} estimates past the bound", truth.len());
        assert_eq!(query(&b, b"never-added"), 0);
        assert!(check(&b).is_ok());
    }

    #[test]
    fn overflow_changes_nothing() {
        let mut b = sketch(10, 3);
        assert_eq!(incr(&mut b, b"x", u32::MAX - 1), Some(u32::MAX - 1));
        let before = b.clone();
        assert_eq!(incr(&mut b, b"x", 2), None);
        assert_eq!(b, before);
        assert_eq!(incr(&mut b, b"x", 1), Some(u32::MAX));
        assert_eq!(incr(&mut b, b"x", 0), Some(u32::MAX));
        assert!(check(&b).is_ok());
    }
}
