//! Bitmaps (`kv.setbit`, `kv.getbit`, `kv.bitcount`, `kv.bitpos`), in blocks
//! of the Bitmap region (`region.rs`).
//!
//! A bitmap is a fixed array of `pg_kv.bitmap_bytes` bytes after a small
//! header. Bit `offset` is bit `7 - offset % 8` of byte `offset / 8`, as in
//! Redis (offset 0 is the most significant bit of the first byte). The header
//! keeps the length Redis' string would have: the bytes up to the highest one
//! `kv.setbit` touched. `kv.bitcount` and `kv.bitpos` ranges, negative indexes
//! included, are relative to that length, exactly as in Redis.

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BitmapHeader {
    pub magic: u32,
    pub reserved: u32,
    /// Length in bytes (highest byte written + 1).
    pub len: u64,
}

pub const MAGIC: u32 = 0x6269_746d; // "bitm"
pub const HEADER: usize = std::mem::size_of::<BitmapHeader>();

pub fn header(block: &[u8]) -> BitmapHeader {
    unsafe { std::ptr::read_unaligned(block.as_ptr().cast()) }
}

fn write_header(block: &mut [u8], h: BitmapHeader) {
    unsafe { std::ptr::write_unaligned(block.as_mut_ptr().cast(), h) }
}

pub fn init(block: &mut [u8]) {
    write_header(block, BitmapHeader { magic: MAGIC, reserved: 0, len: 0 });
}

/// Bits a bitmap of `bytes` data bytes holds.
pub fn capacity_bits(bytes: usize) -> u64 {
    bytes as u64 * 8
}

/// Sets bit `offset` (inside the data) to `value`; returns the old bit.
pub fn setbit(block: &mut [u8], data_bytes: usize, offset: u64, value: bool) -> bool {
    debug_assert!(offset < capacity_bits(data_bytes));
    let mut h = header(block);
    let byte = (offset / 8) as usize;
    let mask = 0x80u8 >> (offset % 8);
    let b = &mut block[HEADER + byte];
    let old = *b & mask != 0;
    if value {
        *b |= mask;
    } else {
        *b &= !mask;
    }
    h.len = h.len.max(byte as u64 + 1);
    write_header(block, h);
    old
}

pub fn getbit(block: &[u8], offset: u64) -> bool {
    let h = header(block);
    let byte = offset / 8;
    byte < h.len && block[HEADER + byte as usize] & (0x80u8 >> (offset % 8)) != 0
}

/// Redis' range rule: negative indexes count from the end of `len` units,
/// then the range is clamped to [0, len - 1]. None for an empty range.
pub fn range(start: i64, end: i64, len: u64) -> Option<(u64, u64)> {
    let len = len as i64;
    if len == 0 {
        return None;
    }
    let (mut s, mut e) = (start, end);
    if s < 0 {
        s += len;
    }
    if e < 0 {
        e += len;
    }
    let s = s.max(0);
    let e = e.max(0).min(len - 1);
    (s <= e).then_some((s as u64, e as u64))
}

fn bit_at(data: &[u8], i: u64) -> bool {
    data[(i / 8) as usize] & (0x80u8 >> (i % 8)) != 0
}

/// Set bits in bits `[first, last]` of `data`.
fn count_bits(data: &[u8], first: u64, last: u64) -> u64 {
    let (fb, lb) = ((first / 8) as usize, (last / 8) as usize);
    if fb == lb {
        return (first..=last).filter(|&i| bit_at(data, i)).count() as u64;
    }
    let head = (first..(fb as u64 + 1) * 8).filter(|&i| bit_at(data, i)).count() as u64;
    let tail = (lb as u64 * 8..=last).filter(|&i| bit_at(data, i)).count() as u64;
    head + tail + data[fb + 1..lb].iter().map(|b| b.count_ones() as u64).sum::<u64>()
}

/// Redis' BITCOUNT over `[start, end]`, in bytes or (`bits`) in bits.
pub fn bitcount(block: &[u8], start: i64, end: i64, bits: bool) -> u64 {
    let h = header(block);
    let data = &block[HEADER..HEADER + h.len as usize];
    let unit = if bits { 1 } else { 8 };
    match range(start, end, h.len * 8 / unit) {
        None => 0,
        Some((s, e)) => count_bits(data, s * unit, e * unit + unit - 1),
    }
}

/// Redis' BITPOS: the first `bit` in `[start, end]` (bytes, or bits with
/// `bits`), or -1. Looking for a 0 with no `end` given, a range of all ones
/// answers the first bit past it, as Redis does.
pub fn bitpos(block: &[u8], bit: bool, start: i64, end: Option<i64>, bits: bool) -> i64 {
    let h = header(block);
    let data = &block[HEADER..HEADER + h.len as usize];
    let unit = if bits { 1 } else { 8 };
    let Some((s, e)) = range(start, end.unwrap_or(-1), h.len * 8 / unit) else {
        return -1;
    };
    let (first, last) = (s * unit, e * unit + unit - 1);
    let mut i = first;
    while i <= last {
        // Skip whole bytes that cannot hold the bit.
        if i % 8 == 0 && i + 7 <= last {
            let b = data[(i / 8) as usize];
            if (bit && b == 0) || (!bit && b == 0xff) {
                i += 8;
                continue;
            }
        }
        if bit_at(data, i) == bit {
            return i as i64;
        }
        i += 1;
    }
    if !bit && end.is_none() {
        (last + 1) as i64
    } else {
        -1
    }
}

/// Header sane, the length inside the data, no bit set past it; `kv.verify()`.
pub fn check(block: &[u8], data_bytes: usize) -> Result<(), String> {
    let h = header(block);
    if h.magic != MAGIC {
        return Err(format!("bad magic {:#x}", h.magic));
    }
    if h.len > data_bytes as u64 || HEADER + data_bytes > block.len() {
        return Err(format!("length {} past the {data_bytes} data bytes", h.len));
    }
    if block[HEADER + h.len as usize..HEADER + data_bytes].iter().any(|&b| b != 0) {
        return Err("bits set past the length".into());
    }
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    fn bitmap(bytes: usize) -> Vec<u8> {
        let mut b = vec![0u8; HEADER + bytes];
        init(&mut b);
        b
    }

    #[test]
    fn redis_examples() {
        // SET mykey "foobar"; BITCOUNT mykey = 26; BITCOUNT 0 0 = 4; 1 1 = 6;
        // BITCOUNT 1 1 BYTE = 6; BITCOUNT 5 30 BIT = 17.
        let mut b = bitmap(64);
        for (i, byte) in b"foobar".iter().enumerate() {
            for j in 0..8 {
                setbit(&mut b, 64, (i * 8 + j) as u64, byte & (0x80 >> j) != 0);
            }
        }
        assert_eq!(header(&b).len, 6);
        assert_eq!(bitcount(&b, 0, -1, false), 26);
        assert_eq!(bitcount(&b, 0, 0, false), 4);
        assert_eq!(bitcount(&b, 1, 1, false), 6);
        assert_eq!(bitcount(&b, 5, 30, true), 17);
        assert_eq!(bitcount(&b, -2, -1, false), 7);
        assert_eq!(bitcount(&b, 4, 2, false), 0);
        // SET mykey "\xff\xf0\x00": BITPOS 0 = 12; "\x00\xff\xf0": BITPOS 1 0 = 8,
        // BITPOS 1 2 = 16, BITPOS 1 2 -1 BYTE = 16, BITPOS 1 7 15 BIT = 8,
        // BITPOS 1 7 -3 BIT = 8; "\x00\x00\x00": BITPOS 1 = -1.
        let mut c = bitmap(8);
        for (i, byte) in [0xffu8, 0xf0, 0x00].iter().enumerate() {
            for j in 0..8 {
                setbit(&mut c, 8, (i * 8 + j) as u64, byte & (0x80 >> j) != 0);
            }
        }
        assert_eq!(bitpos(&c, false, 0, None, false), 12);
        let mut d = bitmap(8);
        for (i, byte) in [0x00u8, 0xff, 0xf0].iter().enumerate() {
            for j in 0..8 {
                setbit(&mut d, 8, (i * 8 + j) as u64, byte & (0x80 >> j) != 0);
            }
        }
        assert_eq!(bitpos(&d, true, 0, None, false), 8);
        assert_eq!(bitpos(&d, true, 2, None, false), 16);
        assert_eq!(bitpos(&d, true, 2, Some(-1), false), 16);
        assert_eq!(bitpos(&d, true, 7, Some(15), true), 8);
        assert_eq!(bitpos(&d, true, 7, Some(-3), true), 8);
        let mut z = bitmap(8);
        for i in 0..24 {
            setbit(&mut z, 8, i, false);
        }
        assert_eq!(bitpos(&z, true, 0, None, false), -1);
        // All ones: a 0 is "found" just past the end only without an end.
        let mut o = bitmap(8);
        for i in 0..16 {
            setbit(&mut o, 8, i, true);
        }
        assert_eq!(bitpos(&o, false, 0, None, false), 16);
        assert_eq!(bitpos(&o, false, 0, Some(-1), false), -1);
        for x in [&b, &c, &d, &z, &o] {
            assert!(check(x, x.len() - HEADER).is_ok());
        }
    }

    #[test]
    fn setbit_returns_the_old_bit_and_grows_the_length() {
        let mut b = bitmap(16);
        assert!(!setbit(&mut b, 16, 100, true));
        assert!(setbit(&mut b, 16, 100, true));
        assert!(getbit(&b, 100) && !getbit(&b, 101) && !getbit(&b, 127));
        assert_eq!(header(&b).len, 13);
        assert!(setbit(&mut b, 16, 100, false));
        assert_eq!(header(&b).len, 13, "clearing a bit keeps the length");
        assert!(!setbit(&mut b, 16, 127, false));
        assert_eq!(header(&b).len, 16);
        assert_eq!(bitcount(&b, 0, -1, false), 0);
        assert!(check(&b, 16).is_ok());
    }
}
