//! Fixed-size element pools for container types (sorted sets, hashes, sets).
//!
//! A container key lives in the main hash table; its slot value is a small
//! header naming an `owner` id. The container's elements are nodes taken from
//! a pool shared by every container of that type, and found through an
//! open-addressing index over (owner, element key) with linear probing and
//! backward-shift deletion.
//!
//! A node is `NodeHead`, then the type's own fields (`extra` bytes, e.g. treap
//! links and a score), then `key_max` bytes for the element key, then
//! `val_max` bytes for its value (0 for types without values).
//!
//! Each pool has its own LWLock; everything here needs it (shared for reads,
//! exclusive for writes). Lock order: a shard lock first, then a pool lock;
//! never two pool locks at once.

use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::store::align_up;

pub const NIL: u32 = u32::MAX;
/// `NodeHead::free_next` of a node in use (free nodes hold the next free node
/// or NIL there).
const IN_USE: u32 = u32::MAX - 1;

#[repr(C)]
pub struct PoolHeader {
    free_head: u32,
    used: u32,
    /// xorshift64 state, e.g. for treap priorities.
    rng: u64,
    /// Source of owner ids; atomic so ids can be taken without the pool lock.
    next_owner: AtomicU64,
}

/// The part of a node every pool type shares.
#[repr(C)]
pub struct NodeHead {
    pub owner: u64,
    pub hash: u64,
    pub key_len: u16,
    pub val_len: u16,
    free_next: u32,
}

/// Where a pool lives in the segment and how big its nodes are.
#[derive(Clone, Copy)]
pub struct PoolGeom {
    pub nodes: u32,
    pub key_max: usize,
    pub val_max: usize,
    extra: usize,
    pub node_size: usize,
    pub index_slots: u32,
    hdr_off: usize,
    nodes_off: usize,
    index_off: usize,
    /// First byte after the pool.
    pub end: usize,
}

impl PoolGeom {
    /// Lays out a pool of `nodes` nodes starting at offset `start`. `extra` is the
    /// size of the type's own node fields (a multiple of 8). Lengths are u16, so
    /// `key_max` and `val_max` must be at most 65535 (the GUC limits).
    pub fn new(start: usize, nodes: u32, extra: usize, key_max: usize, val_max: usize) -> Self {
        let node_size = align_up(size_of::<NodeHead>() + extra + key_max + val_max, 8);
        // At most ~75% full, and at least one empty slot so probes terminate.
        let index_slots = if nodes == 0 { 0 } else { (nodes as u64 * 4).div_ceil(3) as u32 + 1 };
        let hdr_off = align_up(start, 64);
        let nodes_off = align_up(hdr_off + size_of::<PoolHeader>(), 64);
        let index_off = align_up(nodes_off + nodes as usize * node_size, 64);
        let end = index_off + index_slots as usize * size_of::<u32>();
        PoolGeom { nodes, key_max, val_max, extra, node_size, index_slots, hdr_off, nodes_off, index_off, end }
    }
}

/// Process-local view of one pool in the mapped segment.
#[derive(Clone, Copy)]
pub struct Pool {
    pub g: PoolGeom,
    /// Index of the pool's LWLock in the tranche.
    pub lock: u32,
    hdr: *mut PoolHeader,
    nodes: *mut u8,
    index: *mut u32,
}

impl Pool {
    pub unsafe fn attach(g: PoolGeom, base: *mut u8, lock: u32) -> Pool {
        Pool {
            g,
            lock,
            hdr: base.add(g.hdr_off).cast(),
            nodes: base.add(g.nodes_off),
            index: base.add(g.index_off).cast(),
        }
    }

    /// Initializes a freshly zeroed pool: every node free, the index empty.
    pub unsafe fn init(&self) {
        let h = self.hdr;
        (*h).rng = 0x9e37_79b9_7f4a_7c15;
        (*h).used = 0;
        (*h).free_head = if self.g.nodes == 0 { NIL } else { 0 };
        for i in 0..self.g.nodes {
            (*self.head(i)).free_next = if i + 1 == self.g.nodes { NIL } else { i + 1 };
        }
        ptr::write_bytes(self.index.cast::<u8>(), 0xff, self.g.index_slots as usize * size_of::<u32>());
    }

    pub fn enabled(&self) -> bool {
        self.g.nodes > 0
    }

    /// A new container id, unique for the life of the segment.
    pub fn new_owner(&self) -> u64 {
        unsafe { (*self.hdr).next_owner.fetch_add(1, Relaxed) + 1 }
    }

    /// Nodes in use.
    pub unsafe fn used(&self) -> u32 {
        (*self.hdr).used
    }

    /// Next xorshift64 value. Needs the exclusive lock.
    pub unsafe fn rand(&self) -> u64 {
        let mut x = (*self.hdr).rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (*self.hdr).rng = x;
        x
    }

    pub unsafe fn head(&self, n: u32) -> *mut NodeHead {
        self.nodes.add(n as usize * self.g.node_size).cast()
    }

    /// The type's own fields of node `n`. `T` must be the type the pool was laid
    /// out with (`size_of::<T>() == extra`, 8-byte aligned).
    pub unsafe fn extra<T>(&self, n: u32) -> *mut T {
        debug_assert_eq!(size_of::<T>(), self.g.extra);
        self.head(n).cast::<u8>().add(size_of::<NodeHead>()).cast()
    }

    unsafe fn key_ptr(&self, n: u32) -> *mut u8 {
        self.head(n).cast::<u8>().add(size_of::<NodeHead>() + self.g.extra)
    }

    pub unsafe fn key_of<'a>(&self, n: u32) -> &'a [u8] {
        std::slice::from_raw_parts(self.key_ptr(n), (*self.head(n)).key_len as usize)
    }

    pub unsafe fn val_of<'a>(&self, n: u32) -> &'a [u8] {
        std::slice::from_raw_parts(self.key_ptr(n).add(self.g.key_max), (*self.head(n)).val_len as usize)
    }

    /// Replaces node `n`'s value. Needs the exclusive lock; `val` fits `val_max`.
    pub unsafe fn set_val(&self, n: u32, val: &[u8]) {
        ptr::copy_nonoverlapping(val.as_ptr(), self.key_ptr(n).add(self.g.key_max), val.len());
        (*self.head(n)).val_len = val.len() as u16;
    }

    /// Takes a free node and fills its head, key and value; the type's own fields
    /// are left for the caller. Does not index it. Needs the exclusive lock.
    pub unsafe fn alloc(&self, owner: u64, hash: u64, key: &[u8], val: &[u8]) -> Option<u32> {
        // Callers check sizes before taking any lock; refuse rather than overrun.
        if key.len() > self.g.key_max || val.len() > self.g.val_max {
            debug_assert!(false, "element larger than the pool's node");
            return None;
        }
        let n = (*self.hdr).free_head;
        if n == NIL {
            return None;
        }
        let h = self.head(n);
        (*self.hdr).free_head = (*h).free_next;
        (*self.hdr).used += 1;
        ptr::write(h, NodeHead { owner, hash, key_len: key.len() as u16, val_len: 0, free_next: IN_USE });
        ptr::copy_nonoverlapping(key.as_ptr(), self.key_ptr(n), key.len());
        self.set_val(n, val);
        Some(n)
    }

    /// Returns an unindexed node to the free list. Needs the exclusive lock.
    pub unsafe fn free(&self, n: u32) {
        // A double free would put a node on the free list twice and hand it to
        // two owners later; refuse it (kv.verify() reports the accounting).
        if n >= self.g.nodes || !self.in_use(n) {
            debug_assert!(false, "freeing a free or invalid node");
            return;
        }
        (*self.head(n)).free_next = (*self.hdr).free_head;
        (*self.hdr).free_head = n;
        (*self.hdr).used -= 1;
    }

    pub unsafe fn in_use(&self, n: u32) -> bool {
        (*self.head(n)).free_next == IN_USE
    }

    // ---- index: (owner, key) -> node ----

    fn home(&self, hash: u64) -> u32 {
        (hash % self.g.index_slots as u64) as u32
    }

    fn next(&self, p: u32) -> u32 {
        if p + 1 == self.g.index_slots {
            0
        } else {
            p + 1
        }
    }

    /// Returns (index position, node).
    pub unsafe fn find(&self, owner: u64, hash: u64, key: &[u8]) -> Option<(u32, u32)> {
        if self.g.index_slots == 0 {
            return None;
        }
        let mut p = self.home(hash);
        loop {
            let n = *self.index.add(p as usize);
            if n == NIL {
                return None;
            }
            let h = self.head(n);
            if (*h).hash == hash && (*h).owner == owner && self.key_of(n) == key {
                return Some((p, n));
            }
            p = self.next(p);
        }
    }

    /// Indexes node `n` under its head's hash. Needs the exclusive lock.
    pub unsafe fn index_insert(&self, n: u32) {
        let mut p = self.home((*self.head(n)).hash);
        while *self.index.add(p as usize) != NIL {
            p = self.next(p);
        }
        *self.index.add(p as usize) = n;
    }

    /// Removes index position `pos` with backward-shift deletion. Needs the
    /// exclusive lock.
    pub unsafe fn index_remove_at(&self, pos: u32) {
        let m = self.g.index_slots;
        let mut hole = pos;
        let mut j = pos;
        loop {
            j = self.next(j);
            let n = *self.index.add(j as usize);
            if n == NIL {
                break;
            }
            let home = self.home((*self.head(n)).hash);
            if (j + m - home) % m >= (j + m - hole) % m {
                *self.index.add(hole as usize) = n;
                hole = j;
            }
        }
        *self.index.add(hole as usize) = NIL;
    }

    /// Unindexes and frees node `n`, which must be indexed. Needs the exclusive lock.
    pub unsafe fn remove(&self, n: u32) {
        let h = self.head(n);
        if let Some((pos, _)) = self.find((*h).owner, (*h).hash, self.key_of(n)) {
            self.index_remove_at(pos);
        }
        self.free(n);
    }

    // ---- consistency checks for kv.verify() ----

    /// Checks that the free list is well formed and free + used = nodes, and
    /// that the index holds exactly the nodes in use, each reachable from its
    /// home position. Returns the nodes in use.
    pub unsafe fn check(&self) -> Result<u32, String> {
        let mut free = 0u32;
        let mut n = (*self.hdr).free_head;
        while n != NIL {
            free += 1;
            if n >= self.g.nodes || free > self.g.nodes || self.in_use(n) {
                return Err("free list is corrupt".into());
            }
            n = (*self.head(n)).free_next;
        }
        let used = (*self.hdr).used;
        if free + used != self.g.nodes {
            return Err(format!("{free} free + {used} used != {} nodes", self.g.nodes));
        }
        let mut indexed = 0u32;
        for p in 0..self.g.index_slots {
            let n = *self.index.add(p as usize);
            if n == NIL {
                continue;
            }
            indexed += 1;
            if n >= self.g.nodes || !self.in_use(n) {
                return Err(format!("index position {p} points at a free or invalid node"));
            }
            let h = self.head(n);
            if (*h).key_len as usize > self.g.key_max || (*h).val_len as usize > self.g.val_max {
                return Err(format!("node {n} has a key or value longer than the node"));
            }
            if self.find((*h).owner, (*h).hash, self.key_of(n)) != Some((p, n)) {
                return Err(format!("node {n} is not reachable from its home position or is a duplicate"));
            }
        }
        if indexed != used {
            return Err(format!("{indexed} indexed nodes but {used} in use"));
        }
        Ok(used)
    }
}
