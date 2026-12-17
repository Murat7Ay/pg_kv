//! Cuckoo filters (`kv.cf_*`), in blocks of the Cuckoo region (`region.rs`).
//!
//! Partial-key cuckoo hashing (Fan et al., "Cuckoo Filter: Practically Better
//! Than Bloom", 2014): 4-slot buckets of 16-bit fingerprints, a power-of-two
//! number of buckets, and an item's two candidate buckets `i1 = h mod n` and
//! `i2 = i1 xor hash(fp) mod n`, so either one is computable from the other
//! and the fingerprint alone. That is what makes deletion possible.
//!
//! Inserting into two full buckets relocates ("kicks") resident fingerprints
//! up to `MAX_KICKS` times. Every relocation is logged, and when no free slot
//! is found the log is replayed backwards, so a failed insert leaves the
//! filter exactly as it was (54000, never a silently dropped fingerprint).
//!
//! Filters do not scale, like the Bloom filters: an add to a filter holding
//! `capacity` fingerprints fails with 54000 and changes nothing.

use std::hash::Hasher;

pub const BUCKET: usize = 4;
pub const MAX_KICKS: usize = 500;
pub const MAGIC: u32 = 0x6375_636b; // "cuck"
const KEY: (u64, u64) = (0x7067_6b76_6375_636b, 0x6f6f_6669_6c74_6572);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CuckooHeader {
    pub magic: u32,
    /// Fingerprint slots per bucket (always `BUCKET`).
    pub bucket_size: u32,
    /// Number of buckets, a power of two.
    pub buckets: u64,
    /// Items the filter was reserved for.
    pub capacity: u64,
    /// Fingerprints stored (an item added twice is stored twice).
    pub items: u64,
    /// State of the xorshift generator that picks the slot to kick.
    pub rng: u64,
    /// Deletions (`kv.cf_info`).
    pub deletes: u64,
}

pub const HEADER: usize = std::mem::size_of::<CuckooHeader>();

/// Buckets for `capacity` items: enough slots at a 95 % load, rounded up to a
/// power of two.
pub fn buckets_for(capacity: u64) -> u64 {
    let slots = (capacity as f64 / 0.95).ceil() as u64;
    slots.div_ceil(BUCKET as u64).max(1).next_power_of_two()
}

pub fn needed_bytes(capacity: u64) -> u64 {
    (HEADER as u64).saturating_add(buckets_for(capacity).saturating_mul((BUCKET * 2) as u64))
}

/// The largest capacity whose filter fits `block` bytes.
pub fn max_capacity(block: usize) -> u64 {
    let buckets = (block.saturating_sub(HEADER) / (BUCKET * 2)) as u64;
    if buckets == 0 {
        return 0;
    }
    let buckets = 1u64 << (63 - buckets.leading_zeros());
    // Every capacity up to 95 % of the slots maps to at most `buckets` buckets.
    let mut n = (buckets * BUCKET as u64) * 95 / 100;
    while n > 0 && needed_bytes(n) > block as u64 {
        n -= 1;
    }
    while needed_bytes(n + 1) <= block as u64 {
        n += 1;
    }
    n
}

pub fn header(block: &[u8]) -> CuckooHeader {
    unsafe { std::ptr::read_unaligned(block.as_ptr().cast()) }
}

fn write_header(block: &mut [u8], h: CuckooHeader) {
    unsafe { std::ptr::write_unaligned(block.as_mut_ptr().cast(), h) }
}

pub fn init(block: &mut [u8], capacity: u64) {
    let buckets = buckets_for(capacity);
    debug_assert!(needed_bytes(capacity) <= block.len() as u64);
    write_header(
        block,
        CuckooHeader { magic: MAGIC, bucket_size: BUCKET as u32, buckets, capacity, items: 0, rng: 0x9e37_79b9_7f4a_7c15, deletes: 0 },
    );
}

fn slot(block: &[u8], s: u64) -> u16 {
    let o = HEADER + s as usize * 2;
    u16::from_le_bytes([block[o], block[o + 1]])
}

fn set_slot(block: &mut [u8], s: u64, fp: u16) {
    let o = HEADER + s as usize * 2;
    block[o..o + 2].copy_from_slice(&fp.to_le_bytes());
}

/// (fingerprint, first bucket) of an item. Fingerprints are never 0 (0 marks
/// an empty slot).
fn locate(h: &CuckooHeader, item: &[u8]) -> (u16, u64) {
    let mut s = siphasher::sip128::SipHasher13::new_with_keys(KEY.0, KEY.1);
    s.write(item);
    let h128 = siphasher::sip128::Hasher128::finish128(&s);
    let fp = (h128.h2 as u16).max(1);
    (fp, h128.h1 & (h.buckets - 1))
}

fn alt(h: &CuckooHeader, i: u64, fp: u16) -> u64 {
    (i ^ (fp as u64).wrapping_mul(0x5bd1_e995)) & (h.buckets - 1)
}

fn find_in(block: &[u8], b: u64, fp: u16) -> Option<u64> {
    (b * BUCKET as u64..(b + 1) * BUCKET as u64).find(|&s| slot(block, s) == fp)
}

pub fn count(block: &[u8], item: &[u8]) -> u64 {
    let h = header(block);
    let (fp, i1) = locate(&h, item);
    let i2 = alt(&h, i1, fp);
    let in_bucket = |b: u64| (b * BUCKET as u64..(b + 1) * BUCKET as u64).filter(|&s| slot(block, s) == fp).count() as u64;
    if i1 == i2 { in_bucket(i1) } else { in_bucket(i1) + in_bucket(i2) }
}

pub fn contains(block: &[u8], item: &[u8]) -> bool {
    let h = header(block);
    let (fp, i1) = locate(&h, item);
    find_in(block, i1, fp).is_some() || find_in(block, alt(&h, i1, fp), fp).is_some()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Added {
    Added,
    /// `addnx` only: the item (probably) is there already.
    Present,
    /// The filter holds `capacity` fingerprints; nothing changed.
    Full,
    /// No free slot within `MAX_KICKS` relocations; nothing changed.
    NoSlot,
}

/// Adds `item` (again, if `nx` is false and it is there already).
pub fn add(block: &mut [u8], item: &[u8], nx: bool) -> Added {
    let mut h = header(block);
    if nx && contains(block, item) {
        return Added::Present;
    }
    if h.items >= h.capacity {
        return Added::Full;
    }
    let (fp, i1) = locate(&h, item);
    let i2 = alt(&h, i1, fp);
    for b in [i1, i2] {
        if let Some(s) = find_in(block, b, 0) {
            set_slot(block, s, fp);
            h.items += 1;
            write_header(block, h);
            return Added::Added;
        }
    }
    // Both buckets full: kick a random resident and move it to its other
    // bucket, logging each swap so a failure can be undone.
    let mut log = [(0u64, 0u16); MAX_KICKS];
    let mut b = if h.rng & 1 == 0 { i1 } else { i2 };
    let mut fp = fp;
    for entry in log.iter_mut() {
        h.rng ^= h.rng << 13;
        h.rng ^= h.rng >> 7;
        h.rng ^= h.rng << 17;
        let s = b * BUCKET as u64 + h.rng % BUCKET as u64;
        let victim = slot(block, s);
        *entry = (s, victim);
        set_slot(block, s, fp);
        fp = victim;
        b = alt(&h, b, fp);
        if let Some(free) = find_in(block, b, 0) {
            set_slot(block, free, fp);
            h.items += 1;
            write_header(block, h);
            return Added::Added;
        }
    }
    for &(s, prev) in log.iter().rev() {
        set_slot(block, s, prev);
    }
    Added::NoSlot
}

/// Removes one copy of `item`'s fingerprint; false if there is none. Deleting
/// an item that was never added can remove another item's fingerprint (as in
/// every cuckoo filter): only delete what was added.
pub fn delete(block: &mut [u8], item: &[u8]) -> bool {
    let mut h = header(block);
    let (fp, i1) = locate(&h, item);
    let found = find_in(block, i1, fp).or_else(|| find_in(block, alt(&h, i1, fp), fp));
    match found {
        Some(s) => {
            set_slot(block, s, 0);
            h.items -= 1;
            h.deletes += 1;
            write_header(block, h);
            true
        }
        None => false,
    }
}

/// Header sane, the table inside the block, `items` equal to the occupied
/// slots; `kv.verify()`.
pub fn check(block: &[u8]) -> Result<(), String> {
    let h = header(block);
    if h.magic != MAGIC || h.bucket_size != BUCKET as u32 {
        return Err(format!("bad magic {:#x} or bucket size {}", h.magic, h.bucket_size));
    }
    if !h.buckets.is_power_of_two() || (HEADER as u64).saturating_add(h.buckets.saturating_mul((BUCKET * 2) as u64)) > block.len() as u64 {
        return Err(format!("{} buckets do not fit a {} B block", h.buckets, block.len()));
    }
    let used = (0..h.buckets * BUCKET as u64).filter(|&s| slot(block, s) != 0).count() as u64;
    if used != h.items || h.items > h.capacity {
        return Err(format!("{used} occupied slots, header says {} items (capacity {})", h.items, h.capacity));
    }
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    fn filter(capacity: u64) -> Vec<u8> {
        let mut b = vec![0u8; needed_bytes(capacity) as usize];
        init(&mut b, capacity);
        b
    }

    #[test]
    fn add_exists_delete_count() {
        let mut b = filter(1000);
        for i in 0..900 {
            assert_eq!(add(&mut b, format!("i{i}").as_bytes(), false), Added::Added, "item {i}");
        }
        for i in 0..900 {
            assert!(contains(&b, format!("i{i}").as_bytes()), "no false negatives");
        }
        let fp = (0..20_000).filter(|i| contains(&b, format!("o{i}").as_bytes())).count();
        assert!(fp < 20_000 * 3 / 1000, "{fp} false positives");
        assert_eq!(add(&mut b, b"i1", true), Added::Present);
        assert_eq!(add(&mut b, b"i1", false), Added::Added);
        assert_eq!(count(&b, b"i1"), 2);
        assert!(delete(&mut b, b"i1") && delete(&mut b, b"i1"));
        assert!(!contains(&b, b"i1") || count(&b, b"i1") == 0);
        assert!(check(&b).is_ok());
        // i1's two copies are gone; delete every other item added.
        for i in (0..900).filter(|&i| i != 1) {
            assert!(delete(&mut b, format!("i{i}").as_bytes()), "delete {i}");
        }
        assert_eq!(header(&b).items, 0);
        assert!(check(&b).is_ok());
    }

    #[test]
    fn a_failed_insert_changes_nothing() {
        // Capacity well above the slots, so inserts fail by running out of kicks.
        let mut b = vec![0u8; HEADER + 16 * BUCKET * 2];
        init(&mut b, 1);
        let mut h = header(&b);
        h.buckets = 16;
        h.capacity = 1_000;
        write_header(&mut b, h);
        let mut i = 0;
        loop {
            let before = b.clone();
            let r = add(&mut b, format!("f{i}").as_bytes(), false);
            if r == Added::NoSlot {
                // The rng state is the only header field a failure may advance.
                assert_eq!(b[HEADER..], before[HEADER..], "slots restored after a failed insert");
                assert_eq!(header(&b).items, header(&before).items);
                break;
            }
            i += 1;
        }
        assert!(i >= 40, "filled only {i} of 64 slots");
        assert!(check(&b).is_ok());
        for j in 0..i {
            assert!(contains(&b, format!("f{j}").as_bytes()), "item {j} lost by a failed insert");
        }
    }

    #[test]
    fn at_capacity_an_add_changes_nothing() {
        let mut b = filter(10);
        for i in 0..10 {
            assert_eq!(add(&mut b, format!("i{i}").as_bytes(), false), Added::Added);
        }
        let before = b.clone();
        assert_eq!(add(&mut b, b"new", false), Added::Full);
        assert_eq!(add(&mut b, b"i1", true), Added::Present);
        assert_eq!(b, before);
        assert!(delete(&mut b, b"i1"));
        assert_eq!(add(&mut b, b"new", false), Added::Added);
        assert!(check(&b).is_ok());
    }

    #[test]
    fn max_capacity_is_exact() {
        for block in [64usize, 100, 1024, 16384, 1 << 20] {
            let n = max_capacity(block);
            assert!(n == 0 || needed_bytes(n) <= block as u64, "{block} {n}");
            assert!(needed_bytes(n + 1) > block as u64, "{block} {n}");
        }
    }
}
