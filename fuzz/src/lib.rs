//! Fuzz harness for pg_kv's pure-Rust cores.
//!
//! The probabilistic structures and bitmaps (`src/hll.rs`, `bloom.rs`,
//! `cuckoo.rs`, `cms.rs`, `topk.rs`, `bitmap.rs`) work on a byte slice and
//! do not depend on pgrx, so they are compiled here unchanged, by path. Each
//! target decodes its input into a structure's parameters and a sequence of
//! operations, runs them against both the core and a plain model, and checks
//! after every operation that
//! - the core agrees with the model wherever the structure promises an exact
//!   answer (no false negatives, never an underestimate, exact bits, ...);
//! - an operation the core refuses changes nothing, byte for byte;
//! - the structure's own `check()` (the one `kv.verify()` runs) passes.
//!
//! The `check` target feeds arbitrary bytes to every `check()`: `kv.verify()`
//! must report a corrupt block, never panic on one.
//!
//! The targets run under libFuzzer (`cargo +nightly fuzz run <target>
//! --features libfuzzer`) and, on stable, from `tests/replay.rs` over seeded
//! pseudo-random inputs and the saved corpus.

#[path = "../../src/bitmap.rs"]
pub mod core_bitmap;
#[path = "../../src/bloom.rs"]
pub mod core_bloom;
#[path = "../../src/cms.rs"]
pub mod core_cms;
#[path = "../../src/cuckoo.rs"]
pub mod core_cuckoo;
#[path = "../../src/hll.rs"]
pub mod core_hll;
#[path = "../../src/topk.rs"]
pub mod core_topk;

pub mod bitmap;
pub mod bloom;
pub mod check;
pub mod cms;
pub mod cuckoo;
pub mod hll;
pub mod topk;

/// Reads fuzz input as a stream of integers; past the end it yields zeros, so
/// every input, the empty one included, decodes to something.
pub struct Input<'a> {
    data: &'a [u8],
}

impl<'a> Input<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Input { data }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn u8(&mut self) -> u8 {
        match self.data.split_first() {
            Some((&b, rest)) => {
                self.data = rest;
                b
            }
            None => 0,
        }
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.u8(), self.u8()])
    }

    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes([self.u8(), self.u8(), self.u8(), self.u8()])
    }

    pub fn u64(&mut self) -> u64 {
        (self.u32() as u64) | (self.u32() as u64) << 32
    }

    /// A value in `lo..=hi`.
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        let span = hi - lo;
        if span == u64::MAX {
            return self.u64();
        }
        lo + self.u64() % (span + 1)
    }

    /// Up to `max` raw bytes.
    pub fn bytes(&mut self, max: usize) -> &'a [u8] {
        let n = (self.u8() as usize).min(max).min(self.data.len());
        let (b, rest) = self.data.split_at(n);
        self.data = rest;
        b
    }

    /// The rest of the input.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.data)
    }
}

/// An item from a small universe (so operations repeat items), named by
/// `id`; ids map to distinct byte strings of varying length.
pub fn item(id: u64) -> Vec<u8> {
    let mut v = format!("i{id}").into_bytes();
    // Vary the length: some items are long, a few are empty-ish.
    v.extend(std::iter::repeat(b'.').take((id % 7) as usize));
    v
}

/// The largest item id of a run: often tiny, so the same item is added many
/// times (a Cuckoo filter's buckets fill, Top-K items compete), sometimes large.
pub fn universe(inp: &mut Input) -> u64 {
    [0, 1, 3, 15, 63, 1023][inp.u8() as usize % 6]
}
