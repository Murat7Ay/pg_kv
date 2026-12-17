//! Fixed-size block regions for the probabilistic structures and bitmaps.
//!
//! Each structure type (HLL, Bloom, Cuckoo, Count-Min, Top-K, Bitmap) has its
//! own region: `blocks` blocks of `block_size` bytes, preallocated at server
//! start (decision D8: every region defaults to 0 blocks, i.e. disabled).
//! A structure is one block owned by exactly one key; its slot value records
//! the block number and the structure's parameters.
//!
//! Locking: a block's contents are only touched under its key's shard lock
//! (shared to read, exclusive to write), because one key owns it. The
//! region's own LWLock only guards the free list (allocate, free, count).
//! Lock order stays shard -> region.
//!
//! A full region refuses to allocate (54000); live structures are never
//! evicted or overwritten to make room.

use std::mem::size_of;
use std::ptr;

use crate::store::{align_up, KIND_BITMAP, KIND_BLOOM, KIND_CMS, KIND_CUCKOO, KIND_HLL, KIND_TOPK};

/// The structure types that live in regions, in tranche-lock order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegionKind {
    Hll = 0,
    Bloom = 1,
    Cuckoo = 2,
    CountMin = 3,
    Topk = 4,
    Bitmap = 5,
}

pub const N_REGIONS: usize = 6;

impl RegionKind {
    pub const ALL: [RegionKind; N_REGIONS] = [
        RegionKind::Hll,
        RegionKind::Bloom,
        RegionKind::Cuckoo,
        RegionKind::CountMin,
        RegionKind::Topk,
        RegionKind::Bitmap,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    /// The slot kind of keys holding this structure.
    pub fn kind(self) -> u32 {
        match self {
            RegionKind::Hll => KIND_HLL,
            RegionKind::Bloom => KIND_BLOOM,
            RegionKind::Cuckoo => KIND_CUCKOO,
            RegionKind::CountMin => KIND_CMS,
            RegionKind::Topk => KIND_TOPK,
            RegionKind::Bitmap => KIND_BITMAP,
        }
    }

    /// The region of a slot kind, if it lives in one.
    pub fn of_kind(kind: u32) -> Option<RegionKind> {
        RegionKind::ALL.into_iter().find(|r| r.kind() == kind)
    }

    /// Human name, for messages.
    pub fn name(self) -> &'static str {
        match self {
            RegionKind::Hll => "HyperLogLog",
            RegionKind::Bloom => "Bloom filter",
            RegionKind::Cuckoo => "Cuckoo filter",
            RegionKind::CountMin => "Count-Min sketch",
            RegionKind::Topk => "Top-K",
            RegionKind::Bitmap => "bitmap",
        }
    }

    /// The capacity GUC (number of structures; 0 disables the type).
    pub fn guc(self) -> &'static str {
        match self {
            RegionKind::Hll => "pg_kv.max_hyperloglogs",
            RegionKind::Bloom => "pg_kv.max_bloom_filters",
            RegionKind::Cuckoo => "pg_kv.max_cuckoo_filters",
            RegionKind::CountMin => "pg_kv.max_count_min_sketches",
            RegionKind::Topk => "pg_kv.max_topk",
            RegionKind::Bitmap => "pg_kv.max_bitmaps",
        }
    }
}

/// The slot value of a key whose structure lives in a region: its block.
/// The structure's own parameters, if any, are kept in the block.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlockRef {
    pub block: u32,
    pub reserved: u32,
}

impl BlockRef {
    pub fn new(block: u32) -> Self {
        BlockRef { block, reserved: 0 }
    }
}

const NIL: u32 = u32::MAX;
/// `next` of a block in use (free blocks hold the next free block or NIL).
const IN_USE: u32 = u32::MAX - 1;

#[repr(C)]
pub struct RegionHeader {
    free_head: u32,
    used: u32,
}

#[derive(Clone, Copy)]
pub struct RegionGeom {
    pub blocks: u32,
    pub block_size: usize,
    hdr_off: usize,
    next_off: usize,
    data_off: usize,
    pub end: usize,
}

impl RegionGeom {
    pub fn new(start: usize, blocks: u32, block_size: usize) -> Self {
        let block_size = align_up(block_size.max(8), 8);
        let hdr_off = align_up(start, 64);
        let next_off = align_up(hdr_off + size_of::<RegionHeader>(), 64);
        let data_off = align_up(next_off + blocks as usize * size_of::<u32>(), 64);
        let end = data_off + blocks as usize * block_size;
        RegionGeom {
            blocks,
            block_size,
            hdr_off,
            next_off,
            data_off,
            end,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Region {
    pub g: RegionGeom,
    /// Index of the region's LWLock in the tranche.
    pub lock: u32,
    hdr: *mut RegionHeader,
    next: *mut u32,
    data: *mut u8,
}

impl Region {
    pub unsafe fn attach(g: RegionGeom, base: *mut u8, lock: u32) -> Region {
        Region {
            g,
            lock,
            hdr: base.add(g.hdr_off).cast(),
            next: base.add(g.next_off).cast(),
            data: base.add(g.data_off),
        }
    }

    pub unsafe fn init(&self) {
        (*self.hdr).used = 0;
        (*self.hdr).free_head = if self.g.blocks == 0 { NIL } else { 0 };
        for b in 0..self.g.blocks {
            *self.next.add(b as usize) = if b + 1 == self.g.blocks { NIL } else { b + 1 };
        }
    }

    pub fn enabled(&self) -> bool {
        self.g.blocks > 0
    }

    /// Blocks in use. Needs the region lock.
    pub unsafe fn used(&self) -> u32 {
        (*self.hdr).used
    }

    /// Takes a free block and zeroes it; None when the region is full. Needs
    /// the exclusive region lock.
    pub unsafe fn alloc(&self) -> Option<u32> {
        let b = (*self.hdr).free_head;
        if b == NIL {
            return None;
        }
        (*self.hdr).free_head = *self.next.add(b as usize);
        *self.next.add(b as usize) = IN_USE;
        (*self.hdr).used += 1;
        ptr::write_bytes(self.block(b), 0, self.g.block_size);
        Some(b)
    }

    /// Returns block `b` to the free list; a free or invalid block is refused
    /// (it would be handed out twice). Needs the exclusive region lock.
    pub unsafe fn free(&self, b: u32) {
        if !self.in_use(b) {
            debug_assert!(false, "freeing a free or invalid block");
            return;
        }
        *self.next.add(b as usize) = (*self.hdr).free_head;
        (*self.hdr).free_head = b;
        (*self.hdr).used -= 1;
    }

    pub unsafe fn in_use(&self, b: u32) -> bool {
        b < self.g.blocks && *self.next.add(b as usize) == IN_USE
    }

    /// Start of block `b`. Its owner's shard lock guards the contents.
    pub unsafe fn block(&self, b: u32) -> *mut u8 {
        self.data.add(b as usize * self.g.block_size)
    }

    /// Block `b` as bytes. The caller holds the owning key's shard lock
    /// (exclusive for `block_mut`) and `b` is a block that key owns.
    pub unsafe fn block_ref<'a>(&self, b: u32) -> &'a [u8] {
        std::slice::from_raw_parts(self.block(b), self.g.block_size)
    }

    #[allow(clippy::mut_from_ref)]
    pub unsafe fn block_mut<'a>(&self, b: u32) -> &'a mut [u8] {
        std::slice::from_raw_parts_mut(self.block(b), self.g.block_size)
    }

    /// Free list well formed and free + used = blocks. Returns used.
    pub unsafe fn check(&self) -> Result<u32, String> {
        let mut free = 0u32;
        let mut b = (*self.hdr).free_head;
        while b != NIL {
            free += 1;
            if b >= self.g.blocks || free > self.g.blocks || self.in_use(b) {
                return Err("free list is corrupt".into());
            }
            b = *self.next.add(b as usize);
        }
        let used = (*self.hdr).used;
        let marked = (0..self.g.blocks).filter(|&b| self.in_use(b)).count() as u32;
        if free + used != self.g.blocks || marked != used {
            return Err(format!(
                "{free} free + {used} used (marked {marked}) != {} blocks",
                self.g.blocks
            ));
        }
        Ok(used)
    }
}
