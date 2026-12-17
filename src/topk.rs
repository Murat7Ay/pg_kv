//! Top-K (`kv.topk_*`), in blocks of the Top-K region (`region.rs`).
//!
//! HeavyKeeper (Gong et al., 2018), as Redis' TOPK uses it: `depth` rows of
//! `width` buckets, each a 32-bit fingerprint and a 32-bit count, plus a
//! min-heap of the `k` heaviest items seen so far with their estimated
//! counts. An increment of an item goes to its bucket in every row: an empty
//! bucket or one holding the item's fingerprint counts it; a bucket holding
//! another fingerprint is decayed, one unit at a time with probability
//! `decay ^ count`, and taken over once it reaches 0. The item's estimate is
//! the largest count among its buckets; when that reaches the heap's minimum
//! the item enters the heap (or its heap count is raised) and the item it
//! displaces is returned as "expelled".
//!
//! The coin flips come from a xorshift generator whose state lives in the
//! header, so a structure's behaviour is a function of its inputs only.
//! Items are stored in the heap, at most `item_bytes` bytes each (fixed when
//! the structure is reserved). Counts saturate at `u32::MAX`.

use std::hash::Hasher;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TopkHeader {
    pub magic: u32,
    /// Heap size: the number of top items kept.
    pub k: u32,
    /// Buckets per row.
    pub width: u32,
    /// Rows.
    pub depth: u32,
    /// Largest item, in bytes.
    pub item_bytes: u32,
    /// Items in the heap (at most `k`).
    pub heap_len: u32,
    pub decay: f64,
    /// xorshift64 state for the decay coin flips.
    pub rng: u64,
}

pub const MAGIC: u32 = 0x746f_706b; // "topk"
pub const HEADER: usize = std::mem::size_of::<TopkHeader>();
const KEY: (u64, u64) = (0x7067_6b76_746f_706b, 0x6865_6176_796b_6570);
/// Largest increment of one call (each unit may flip a decay coin per row).
pub const MAX_INCREMENT: u32 = 100_000;
/// Heap entry: count (4), fingerprint (4), length (2), padding (2), item.
const ENTRY_FIXED: usize = 12;

fn entry_size(item_bytes: u32) -> usize {
    (ENTRY_FIXED + item_bytes as usize).div_ceil(8) * 8
}

/// Bytes a structure with these parameters needs, header included.
pub fn needed_bytes(k: u64, width: u64, depth: u64, item_bytes: u32) -> u64 {
    (HEADER as u64)
        .saturating_add(width.saturating_mul(depth).saturating_mul(8))
        .saturating_add(k.saturating_mul(entry_size(item_bytes) as u64))
}

pub fn header(block: &[u8]) -> TopkHeader {
    unsafe { std::ptr::read_unaligned(block.as_ptr().cast()) }
}

fn write_header(block: &mut [u8], h: TopkHeader) {
    unsafe { std::ptr::write_unaligned(block.as_mut_ptr().cast(), h) }
}

/// Initializes a zeroed block. The caller checked the parameters and that
/// they fit.
pub fn init(block: &mut [u8], k: u32, width: u32, depth: u32, decay: f64, item_bytes: u32) {
    debug_assert!(needed_bytes(k as u64, width as u64, depth as u64, item_bytes) <= block.len() as u64);
    write_header(
        block,
        TopkHeader { magic: MAGIC, k, width, depth, item_bytes, heap_len: 0, decay, rng: 0x2545_f491_4f6c_dd1d },
    );
}

fn rd32(block: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([block[o], block[o + 1], block[o + 2], block[o + 3]])
}

fn wr32(block: &mut [u8], o: usize, v: u32) {
    block[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// Offset of bucket `i` (row-major).
fn bucket_off(i: usize) -> usize {
    HEADER + i * 8
}

fn heap_off(h: &TopkHeader, i: usize) -> usize {
    HEADER + (h.width as usize * h.depth as usize) * 8 + i * entry_size(h.item_bytes)
}

struct Entry<'a> {
    count: u32,
    fp: u32,
    item: &'a [u8],
}

fn entry<'a>(block: &'a [u8], h: &TopkHeader, i: usize) -> Entry<'a> {
    let o = heap_off(h, i);
    let len = u16::from_le_bytes([block[o + 8], block[o + 9]]) as usize;
    Entry { count: rd32(block, o), fp: rd32(block, o + 4), item: &block[o + ENTRY_FIXED..o + ENTRY_FIXED + len] }
}

fn set_count(block: &mut [u8], h: &TopkHeader, i: usize, c: u32) {
    let o = heap_off(h, i);
    wr32(block, o, c);
}

fn write_entry(block: &mut [u8], h: &TopkHeader, i: usize, count: u32, fp: u32, item: &[u8]) {
    let o = heap_off(h, i);
    let size = entry_size(h.item_bytes);
    block[o..o + size].fill(0);
    wr32(block, o, count);
    wr32(block, o + 4, fp);
    block[o + 8..o + 10].copy_from_slice(&(item.len() as u16).to_le_bytes());
    block[o + ENTRY_FIXED..o + ENTRY_FIXED + item.len()].copy_from_slice(item);
}

fn swap_entries(block: &mut [u8], h: &TopkHeader, a: usize, b: usize) {
    if a == b {
        return;
    }
    let size = entry_size(h.item_bytes);
    let (oa, ob) = (heap_off(h, a), heap_off(h, b));
    let (lo, hi) = (oa.min(ob), oa.max(ob));
    let (first, second) = block.split_at_mut(hi);
    first[lo..lo + size].swap_with_slice(&mut second[..size]);
}

fn sift_down(block: &mut [u8], h: &TopkHeader, mut i: usize) {
    let n = h.heap_len as usize;
    loop {
        let (l, r) = (2 * i + 1, 2 * i + 2);
        let mut m = i;
        if l < n && entry(block, h, l).count < entry(block, h, m).count {
            m = l;
        }
        if r < n && entry(block, h, r).count < entry(block, h, m).count {
            m = r;
        }
        if m == i {
            return;
        }
        swap_entries(block, h, i, m);
        i = m;
    }
}

fn sift_up(block: &mut [u8], h: &TopkHeader, mut i: usize) {
    while i > 0 {
        let p = (i - 1) / 2;
        if entry(block, h, p).count <= entry(block, h, i).count {
            return;
        }
        swap_entries(block, h, i, p);
        i = p;
    }
}

/// (fingerprint, first hash, step) of an item. Fingerprints are never 0.
fn hashes(item: &[u8]) -> (u32, u64, u64) {
    let mut s = siphasher::sip128::SipHasher13::new_with_keys(KEY.0, KEY.1);
    s.write(item);
    let h = siphasher::sip128::Hasher128::finish128(&s);
    (((h.h2 >> 32) as u32).max(1), h.h1, (h.h2 as u32 as u64) | 1)
}

fn find(block: &[u8], h: &TopkHeader, fp: u32, item: &[u8]) -> Option<usize> {
    (0..h.heap_len as usize).find(|&i| {
        let e = entry(block, h, i);
        e.fp == fp && e.item == item
    })
}

fn next_rng(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Adds `by` (1..=MAX_INCREMENT) to `item`; returns the item it expelled
/// from the top-k, if any. The caller checked that `item` fits `item_bytes`.
pub fn add(block: &mut [u8], item: &[u8], by: u32) -> Option<Vec<u8>> {
    let mut h = header(block);
    let (fp, a, b) = hashes(item);
    let (w, d) = (h.width as u64, h.depth as u64);
    let mut max_count = 0u32;
    for r in 0..d {
        let o = bucket_off((r * w + a.wrapping_add(r.wrapping_mul(b)) % w) as usize);
        let (bfp, mut count) = (rd32(block, o), rd32(block, o + 4));
        if count == 0 || bfp == fp {
            count = count.saturating_add(by);
            wr32(block, o, fp);
            wr32(block, o + 4, count);
            max_count = max_count.max(count);
            continue;
        }
        // Another item holds the bucket: decay it one unit at a time.
        // The unit that empties the bucket, and those after it, count for
        // the new item.
        let mut left = by;
        while left > 0 {
            let p = h.decay.powi(count.min(i32::MAX as u32) as i32);
            let coin = (next_rng(&mut h.rng) >> 11) as f64 / (1u64 << 53) as f64;
            if coin < p {
                count -= 1;
                if count == 0 {
                    break;
                }
            }
            left -= 1;
        }
        if count == 0 {
            wr32(block, o, fp);
            wr32(block, o + 4, left);
            max_count = max_count.max(left);
        } else {
            wr32(block, o + 4, count);
        }
    }
    let mut expelled = None;
    if let Some(i) = find(block, &h, fp, item) {
        // Its estimate can only rise here; the heap keeps the larger value.
        if max_count > entry(block, &h, i).count {
            set_count(block, &h, i, max_count);
            sift_down(block, &h, i);
        }
    } else if h.heap_len < h.k {
        if max_count > 0 {
            let i = h.heap_len as usize;
            h.heap_len += 1;
            write_entry(block, &h, i, max_count, fp, item);
            sift_up(block, &h, i);
        }
    } else if max_count > entry(block, &h, 0).count {
        expelled = Some(entry(block, &h, 0).item.to_vec());
        write_entry(block, &h, 0, max_count, fp, item);
        sift_down(block, &h, 0);
    }
    write_header(block, h);
    expelled
}

/// True if `item` is in the top-k.
pub fn query(block: &[u8], item: &[u8]) -> bool {
    let h = header(block);
    let (fp, _, _) = hashes(item);
    find(block, &h, fp, item).is_some()
}

/// The top-k items with their estimated counts, heaviest first (ties by item).
pub fn list(block: &[u8]) -> Vec<(Vec<u8>, u32)> {
    let h = header(block);
    let mut v: Vec<(Vec<u8>, u32)> = (0..h.heap_len as usize)
        .map(|i| {
            let e = entry(block, &h, i);
            (e.item.to_vec(), e.count)
        })
        .collect();
    v.sort_by(|x, y| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
    v
}

/// Header sane, the tables inside the block, the heap a min-heap of distinct
/// items that fit `item_bytes`; `kv.verify()`.
pub fn check(block: &[u8]) -> Result<(), String> {
    let h = header(block);
    if h.magic != MAGIC {
        return Err(format!("bad magic {:#x}", h.magic));
    }
    if h.k == 0 || h.width == 0 || h.depth == 0 || !(h.decay > 0.0 && h.decay <= 1.0) || h.item_bytes > u16::MAX as u32
    {
        return Err(format!("bad parameters k {} width {} depth {} decay {}", h.k, h.width, h.depth, h.decay));
    }
    if needed_bytes(h.k as u64, h.width as u64, h.depth as u64, h.item_bytes) > block.len() as u64 {
        return Err(format!("k {} x {} x {} does not fit a {} B block", h.k, h.width, h.depth, block.len()));
    }
    if h.heap_len > h.k {
        return Err(format!("{} heap entries for k {}", h.heap_len, h.k));
    }
    let n = h.heap_len as usize;
    for i in 0..n {
        let o = heap_off(&h, i);
        let len = u16::from_le_bytes([block[o + 8], block[o + 9]]) as u32;
        if len > h.item_bytes {
            return Err(format!("heap entry {i} is {len} bytes, more than {}", h.item_bytes));
        }
        let e = entry(block, &h, i);
        if e.count == 0 || hashes(e.item).0 != e.fp {
            return Err(format!("heap entry {i}: count {} or fingerprint is wrong", e.count));
        }
        if i > 0 && entry(block, &h, (i - 1) / 2).count > e.count {
            return Err(format!("heap order broken at entry {i}"));
        }
        if (0..i).any(|j| entry(block, &h, j).item == e.item) {
            return Err(format!("heap entry {i} is a duplicate"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    fn topk(k: u32, width: u32, depth: u32) -> Vec<u8> {
        let mut b = vec![0u8; needed_bytes(k as u64, width as u64, depth as u64, 32) as usize];
        init(&mut b, k, width, depth, 0.9, 32);
        b
    }

    #[test]
    fn finds_the_heavy_hitters() {
        let mut b = topk(5, 100, 5);
        // Items h1..h5 with weights 500..100 among 2000 light items seen once or twice.
        for round in 0..500u32 {
            for j in 1..=5u32 {
                if round < 600 - 100 * j {
                    add(&mut b, format!("h{j}").as_bytes(), 1);
                }
            }
            for l in 0..4u32 {
                add(&mut b, format!("l{}", (round * 4 + l) % 2000).as_bytes(), 1);
            }
            assert!(check(&b).is_ok(), "round {round}: {:?}", check(&b));
        }
        let top: Vec<String> = list(&b).into_iter().map(|(i, _)| String::from_utf8(i).unwrap_or_default()).collect();
        assert_eq!(top, ["h1", "h2", "h3", "h4", "h5"]);
        let counts: Vec<u32> = list(&b).into_iter().map(|(_, c)| c).collect();
        for (j, c) in counts.iter().enumerate() {
            let truth = 500 - 100 * j as u32;
            assert!(*c <= truth && *c * 10 >= truth * 9, "h{} counted {c} of {truth}", j + 1);
        }
        assert!(query(&b, b"h1") && !query(&b, b"l7"));
    }

    #[test]
    fn expels_the_minimum_and_reports_it() {
        let mut b = topk(2, 50, 3);
        assert_eq!(add(&mut b, b"a", 5), None);
        assert_eq!(add(&mut b, b"b", 3), None);
        // c (4) beats b (3), the heap minimum.
        assert_eq!(add(&mut b, b"c", 4), Some(b"b".to_vec()));
        assert_eq!(list(&b), vec![(b"a".to_vec(), 5), (b"c".to_vec(), 4)]);
        // A repeated item updates its own entry and expels nothing.
        assert_eq!(add(&mut b, b"c", 3), None);
        assert_eq!(list(&b), vec![(b"c".to_vec(), 7), (b"a".to_vec(), 5)]);
        assert!(check(&b).is_ok());
    }
}
