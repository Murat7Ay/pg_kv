//! Shared-memory layout and the sharded open-addressing hash table.
//!
//! The segment holds a header, per-shard bookkeeping, the hash-table slots and
//! the sorted-set region (see `zset.rs`). Each shard is an open-addressing table
//! with linear probing and backward-shift deletion (no tombstones), kept at most
//! ~75% full. Every slot has a fixed size of `max_key_bytes + max_value_bytes`
//! plus a header, and a `kind` that says how its value bytes are interpreted.

use pgrx::pg_sys;
use pgrx::pg_sys::panic::ErrorReport;
use pgrx::prelude::*;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

use crate::pool::{Pool, PoolGeom};
use crate::list::{self, LNode, ListVal};
use crate::region::{BlockRef, Region, RegionGeom, RegionKind, N_REGIONS};
use crate::zset::ZNode;

pub const MAGIC: u64 = 0x7067_6b76_0000_000b;
/// Live entries inspected per eviction (sampled LRU, like Redis' maxmemory-samples).
const EVICTION_SAMPLES: usize = 16;
/// Slots the sweeper scans per shard-lock acquisition, so a sweep never holds a
/// shard's exclusive lock for a whole large shard.
pub const SWEEP_CHUNK: u32 = 1024;

pub const EMPTY: u32 = 0;
pub const LIVE: u32 = 1;

/// Value kinds. As in Redis, an operation on a key holding another kind fails
/// with WRONGTYPE, while `set` and `del` work on any kind.
pub const KIND_STRING: u32 = 0;
pub const KIND_BUCKET: u32 = 1;
pub const KIND_ZSET: u32 = 2;
/// A lock taken with `kv.lock`: the value is the owner's token and there is
/// always a TTL. Only `kv.unlock` / `kv.extend` with the token, expiry, the
/// owner-only `kv.force_unlock` and `kv.flush` can change or remove it; it is
/// never evicted. See `lock.rs`.
pub const KIND_LOCK: u32 = 3;
/// A hash: field -> value pairs in the hash element pool (`hash.rs`).
pub const KIND_HASH: u32 = 4;
/// A set: unique members in the set element pool (`set.rs`).
pub const KIND_SET: u32 = 5;
/// Binary data from `kv.set_bytea`: any bytes, returned unchanged.
pub const KIND_BYTES: u32 = 6;
/// A jsonb value from `kv.set_jsonb`, stored as its canonical text
/// (`jsonb_out`) and parsed again by `kv.get_jsonb`.
pub const KIND_JSON: u32 = 7;
/// A HyperLogLog (`kv.pfadd`): the value is a `BlockRef` into the HLL region.
pub const KIND_HLL: u32 = 8;
/// A Bloom filter (`kv.bf_add`): a `BlockRef` into the Bloom region.
pub const KIND_BLOOM: u32 = 9;
/// A Cuckoo filter (`kv.cf_add`): a `BlockRef` into the Cuckoo region.
pub const KIND_CUCKOO: u32 = 10;
/// A Count-Min sketch (`kv.cms_incrby`): a `BlockRef` into the Count-Min region.
pub const KIND_CMS: u32 = 11;
/// A Top-K (`kv.topk_add`): a `BlockRef` into the Top-K region.
pub const KIND_TOPK: u32 = 12;
/// A bitmap (`kv.setbit`): a `BlockRef` into the Bitmap region.
pub const KIND_BITMAP: u32 = 13;
pub const KIND_MAX: u32 = KIND_BITMAP;

#[repr(C)]
pub struct Header {
    pub magic: u64,
    /// SipHash keys for key and member hashing, drawn at segment creation so
    /// clients cannot precompute colliding keys (hash flooding).
    pub hash_seed: [u64; 2],
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub sets: AtomicU64,
    pub evictions: AtomicU64,
    pub expired: AtomicU64,
    /// kv.lock calls refused because the key's shard was at its lock quota.
    pub lock_rejections: AtomicU64,
    /// Completed passes of the sweeper over every shard.
    pub sweeper_runs: AtomicU64,
    /// When the counters were last reset (PostgreSQL TimestampTz: segment
    /// creation or `kv.stats_reset()`).
    pub stats_reset: AtomicI64,
}

impl Header {
    /// Zeroes the cumulative counters (not the gauges, which are recomputed).
    pub fn reset_counters(&self, at: i64) {
        for c in [
            &self.hits,
            &self.misses,
            &self.sets,
            &self.evictions,
            &self.expired,
            &self.lock_rejections,
            &self.sweeper_runs,
        ] {
            c.store(0, Relaxed);
        }
        self.stats_reset.store(at, Relaxed);
    }
}

/// Per-shard bookkeeping, protected by the shard's LWLock.
#[repr(C)]
pub struct Shard {
    pub count: u32,
    /// Live entries that have a TTL; lets purges skip shards with nothing to expire.
    pub ttl_count: u32,
    /// Where the next eviction sample starts, so evictions rotate through the shard.
    pub hand: u32,
    /// Entries of KIND_LOCK, live or expired but not yet reclaimed. Kept at or
    /// below `Geometry::lock_cap_per_shard`.
    pub locks: u32,
    /// Lower bound of the expiry of every lock in the shard (0 = unknown):
    /// no lock can have expired before it, so a `kv.lock` at the quota skips
    /// the full-shard purge until then.
    pub lock_min_expire: i64,
}

/// Slot header; the key bytes follow it, then the value bytes at `key_max`.
#[repr(C)]
pub struct Slot {
    pub state: u32,
    pub key_len: u32,
    pub val_len: u32,
    pub kind: u32,
    pub hash: u64,
    /// Absolute expiry on the `clock()` timeline (microseconds); 0 = never.
    pub expire_at: i64,
    /// Last read or write. Readers update it under a shared lock, hence atomic.
    pub last_access: AtomicI64,
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub nshards: u32,
    pub slots_per_shard: u32,
    pub cap_per_shard: u32,
    /// Most lock entries a shard may hold. Below `cap_per_shard`, so a full
    /// shard always has evictable entries and ordinary inserts never fail.
    pub lock_cap_per_shard: u32,
    pub key_max: usize,
    pub val_max: usize,
    pub slot_size: usize,
    pub shards_off: usize,
    pub slots_off: usize,
    /// Sorted-set element pool (`pg_kv.max_zset_members` nodes; 0 disables
    /// sorted sets).
    pub zpool: PoolGeom,
    /// Hash element pool (`pg_kv.max_hash_fields` nodes; 0 disables hashes).
    pub hpool: PoolGeom,
    /// Set element pool (`pg_kv.max_set_members` nodes; 0 disables sets).
    pub spool: PoolGeom,
    /// One fixed-size block region per `RegionKind` (0 blocks = disabled).
    pub regions: [RegionGeom; N_REGIONS],
    pub total: usize,
}

/// Server settings that size the segment (all `PGC_POSTMASTER` GUCs).
pub struct Limits {
    pub max_entries: i32,
    pub key_max: i32,
    pub val_max: i32,
    pub shards: i32,
    pub zset_members: i32,
    pub member_max: i32,
    pub lock_percent: i32,
    pub hash_fields: i32,
    pub hash_field_max: i32,
    pub hash_value_max: i32,
    pub set_members: i32,
    pub set_member_max: i32,
    /// Per `RegionKind`: (structures, bytes per structure).
    pub regions: [(i32, usize); N_REGIONS],
}

impl Geometry {
    pub fn new(l: &Limits) -> Self {
        let Limits { max_entries, key_max, val_max, shards, zset_members, member_max, lock_percent, .. } = *l;
        let nshards = shards.max(1) as u32;
        let max_entries = max_entries.max(1) as u64;
        let cap_per_shard = max_entries.div_ceil(nshards as u64).max(1) as u32;
        // Stay at most ~75% full so probes are short, and guarantee at least one
        // empty slot per shard so every probe sequence terminates.
        let slots_per_shard = (cap_per_shard as u64 * 4).div_ceil(3) as u32 + 1;
        // At least one non-lock entry must fit, so eviction always finds a victim.
        let lock_percent = lock_percent.clamp(1, 90) as u64;
        let lock_cap_per_shard =
            ((cap_per_shard as u64 * lock_percent / 100) as u32).clamp(1, cap_per_shard.saturating_sub(1).max(1));
        let key_max = key_max as usize;
        let val_max = val_max as usize;
        let slot_size = align_up(size_of::<Slot>() + key_max + val_max, 8);
        let shards_off = align_up(size_of::<Header>(), 64);
        let slots_off = align_up(shards_off + nshards as usize * size_of::<Shard>(), 64);

        let slots_end = slots_off + nshards as usize * slots_per_shard as usize * slot_size;
        let zpool =
            PoolGeom::new(slots_end, zset_members.max(0) as u32, size_of::<ZNode>(), member_max as usize, 0);
        let hpool = PoolGeom::new(
            zpool.end,
            l.hash_fields.max(0) as u32,
            size_of::<LNode>(),
            l.hash_field_max as usize,
            l.hash_value_max as usize,
        );
        let spool = PoolGeom::new(
            hpool.end,
            l.set_members.max(0) as u32,
            size_of::<LNode>(),
            l.set_member_max as usize,
            0,
        );
        let mut end = spool.end;
        let regions = std::array::from_fn(|r| {
            let (blocks, size) = l.regions[r];
            let g = RegionGeom::new(end, blocks.max(0) as u32, size);
            end = g.end;
            g
        });
        let total = end;
        Geometry {
            nshards,
            slots_per_shard,
            cap_per_shard,
            lock_cap_per_shard,
            key_max,
            val_max,
            slot_size,
            shards_off,
            slots_off,
            zpool,
            hpool,
            spool,
            regions,
            total,
        }
    }

    /// LWLocks in the tranche: one per shard, one per element pool, then one
    /// per region.
    pub fn nlocks(&self) -> u32 {
        self.nshards + 3 + N_REGIONS as u32
    }

    /// Tranche index of a region's lock.
    pub fn region_lock(&self, r: RegionKind) -> u32 {
        self.nshards + 3 + r.index() as u32
    }

    /// Tranche index of the set pool's lock.
    pub fn spool_lock(&self) -> u32 {
        self.nshards + 2
    }

    /// Tranche index of the hash pool's lock.
    pub fn hpool_lock(&self) -> u32 {
        self.nshards + 1
    }

    /// Tranche index of the sorted-set pool's lock.
    pub fn zpool_lock(&self) -> u32 {
        self.nshards
    }
}

pub const fn align_up(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

/// The clock for TTLs, `last_access` and token buckets, in microseconds.
///
/// It is `CLOCK_BOOTTIME` on Linux (monotonic, and it keeps counting while the
/// machine is suspended) and `CLOCK_MONOTONIC` elsewhere. Unlike the wall clock,
/// NTP steps and manual clock changes cannot shorten or extend TTLs. Values are
/// only comparable within one boot, which is enough: the shared segment does not
/// outlive the postmaster.
pub fn clock() -> i64 {
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(not(target_os = "linux"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // clock_gettime cannot fail for a valid clock id and pointer.
    unsafe { libc::clock_gettime(CLOCK, &mut ts) };
    // Never 0, which means "no expiry" in a slot.
    (ts.tv_sec as i64).saturating_mul(1_000_000).saturating_add(ts.tv_nsec as i64 / 1000).max(1)
}

/// The raw bytes of a plain-old-data value, for storing it in a slot.
pub fn as_bytes<T: Copy>(v: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts((v as *const T).cast::<u8>(), size_of::<T>()) }
}

pub unsafe fn is_expired(s: *mut Slot, now: i64) -> bool {
    (*s).expire_at != 0 && (*s).expire_at <= now
}

/// Raises an ERROR with a specific SQLSTATE, so clients can tell a WRONGTYPE
/// from a full pool without parsing message text.
pub fn raise(code: PgSqlErrorCode, message: impl Into<String>, hint: Option<&str>) -> ! {
    let mut report = ErrorReport::new(code, message.into(), function_name!());
    if let Some(hint) = hint {
        report = report.set_hint(hint);
    }
    report.report(PgLogLevel::ERROR);
    unreachable!()
}

/// Which element pool an error is about.
#[derive(Clone, Copy)]
pub enum PoolKind {
    Zset,
    Hash,
    Set,
}

/// Errors detected while a lock is held; raised only after the locks are released.
pub enum KvError {
    WrongType,
    /// The region of this structure type has no free block.
    RegionFull(RegionKind),
    /// A reservation (`kv.bf_reserve`, ...) for a key that already exists.
    KeyExists,
    /// A non-scaling structure already holds the items it was sized for.
    AtCapacity(RegionKind, u64),
    /// A Cuckoo filter found no free slot for an item within its relocation
    /// limit (the filter holds this many items); nothing changed.
    NoFreeSlot(RegionKind, u64),
    /// An item longer than the structure stores (bytes, limit).
    ItemTooLong(RegionKind, usize, usize),
    NotInteger,
    Overflow,
    /// The element pool of this container type has no free node.
    PoolFull(PoolKind),
    NotANumber,
    /// kv.lock: the key's shard already holds its quota of live locks.
    LockQuota,
    /// A write without the token on a key that holds a live lock.
    Locked,
    /// Stored text is not valid UTF-8 (written from a database with another
    /// encoding; the keyspace is shared by the whole cluster).
    BadEncoding,
    /// The shard is full and nothing in it can be evicted (should not happen:
    /// the lock quota keeps evictable entries in every full shard).
    ShardFull,
}

impl KvError {
    pub fn raise(self) -> ! {
        use PgSqlErrorCode::*;
        match self {
            KvError::WrongType => raise(
                ERRCODE_WRONG_OBJECT_TYPE,
                "pg_kv: WRONGTYPE operation against a key holding the wrong kind of value",
                None,
            ),
            KvError::RegionFull(r) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("pg_kv: the {} region is full ({} structures)", r.name(), crate::kv().region(r).g.blocks),
                Some(&format!("Raise {} (requires a restart) or delete structures of this type.", r.guc())),
            ),
            KvError::KeyExists => raise(
                ERRCODE_DUPLICATE_OBJECT,
                "pg_kv: key already exists",
                Some("Delete the key first, or add to the existing structure."),
            ),
            KvError::AtCapacity(r, cap) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("pg_kv: the {} is full: it holds the {cap} items it was reserved for", r.name()),
                Some("Reserve a larger one under a new key; filters do not grow, so their error rate stays as configured."),
            ),
            KvError::ItemTooLong(r, len, max) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("pg_kv: item is {len} bytes; this {} stores items of at most {max} bytes", r.name()),
                Some("The item size is fixed when the structure is created (pg_kv.max_topk_item_bytes)."),
            ),
            KvError::NoFreeSlot(r, items) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("pg_kv: the {} has no free slot for this item ({items} items stored); nothing was changed", r.name()),
                Some("The item's buckets are full; reserve a larger filter under a new key."),
            ),
            KvError::NotInteger => raise(ERRCODE_INVALID_TEXT_REPRESENTATION, "pg_kv: value is not an integer", None),
            KvError::Overflow => raise(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE, "pg_kv: increment would overflow", None),
            KvError::PoolFull(PoolKind::Zset) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                "pg_kv: the sorted-set member pool is full",
                Some("Raise pg_kv.max_zset_members (requires a restart) or remove members."),
            ),
            KvError::PoolFull(PoolKind::Hash) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                "pg_kv: the hash field pool is full",
                Some("Raise pg_kv.max_hash_fields (requires a restart) or remove fields."),
            ),
            KvError::PoolFull(PoolKind::Set) => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                "pg_kv: the set member pool is full",
                Some("Raise pg_kv.max_set_members (requires a restart) or remove members."),
            ),
            KvError::NotANumber => {
                raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: resulting score is not a number", None)
            }
            KvError::LockQuota => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                "pg_kv: too many live locks in this key's shard",
                Some("Release locks, use shorter lock TTLs, or raise pg_kv.max_entries or pg_kv.lock_shard_percent (requires a restart)."),
            ),
            KvError::Locked => raise(
                ERRCODE_OBJECT_IN_USE,
                "pg_kv: key holds a lock; only kv.unlock or kv.extend with its token can change it",
                Some("Wait for the lock to expire, release it with its token, or as the extension owner use kv.force_unlock()."),
            ),
            KvError::BadEncoding => raise(
                ERRCODE_CHARACTER_NOT_IN_REPERTOIRE,
                "pg_kv: stored text is not valid UTF-8",
                Some("pg_kv is shared by every database of the cluster; use UTF-8 databases only."),
            ),
            KvError::ShardFull => raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                "pg_kv: no room for a new key: nothing in its shard can be evicted",
                None,
            ),
        }
    }
}

/// Releases an LWLock on drop. Mirrors pgrx's PgLwLock: if we are unwinding from
/// a Postgres ERROR the lock is released by transaction abort instead.
pub struct LockGuard(*mut pg_sys::LWLock);

impl Drop for LockGuard {
    fn drop(&mut self) {
        unsafe {
            if pg_sys::InterruptHoldoffCount > 0 {
                pg_sys::LWLockRelease(self.0);
            }
        }
    }
}

/// Process-local view of the shared segment. Lock order is always a shard lock
/// first, then the sorted-set lock; nothing takes a shard lock while holding the
/// sorted-set lock.
#[derive(Clone, Copy)]
pub struct Kv {
    pub g: Geometry,
    /// Copy of `Header::hash_seed`, fixed once the segment is created.
    seed: [u64; 2],
    pub hdr: *mut Header,
    pub(crate) shards: *mut Shard,
    pub(crate) slots: *mut u8,
    /// Sorted-set element pool.
    pub zpool: Pool,
    /// Hash element pool.
    pub hpool: Pool,
    /// Set element pool.
    pub spool: Pool,
    /// Fixed-size block regions, indexed by `RegionKind`.
    pub regions: [Region; N_REGIONS],
    pub(crate) locks: *mut pg_sys::LWLockPadded,
}

impl Kv {
    /// Builds the view over the mapped segment, initializing it when `fresh`.
    pub unsafe fn attach(g: Geometry, base: *mut u8, locks: *mut pg_sys::LWLockPadded, fresh: bool) -> Kv {
        let mut kv = Kv {
            g,
            seed: [0; 2],
            hdr: base.cast(),
            shards: base.add(g.shards_off).cast(),
            slots: base.add(g.slots_off),
            zpool: Pool::attach(g.zpool, base, g.zpool_lock()),
            hpool: Pool::attach(g.hpool, base, g.hpool_lock()),
            spool: Pool::attach(g.spool, base, g.spool_lock()),
            regions: std::array::from_fn(|r| Region::attach(g.regions[r], base, g.region_lock(RegionKind::ALL[r]))),
            locks,
        };
        if fresh {
            ptr::write_bytes(base, 0, g.total);
            (*kv.hdr).magic = MAGIC;
            (*kv.hdr).stats_reset.store(pg_sys::GetCurrentTimestamp(), Relaxed);
            let mut seed = [0u8; 16];
            if !pg_sys::pg_strong_random(seed.as_mut_ptr().cast(), seed.len()) {
                // No strong randomness: fall back to the clock and pid. Weaker
                // against flooding, still correct.
                seed[..8].copy_from_slice(&clock().to_le_bytes());
                seed[8..].copy_from_slice(&(std::process::id() as u64).to_le_bytes());
            }
            (*kv.hdr).hash_seed = [
                u64::from_le_bytes(seed[..8].try_into().unwrap_or_default()),
                u64::from_le_bytes(seed[8..].try_into().unwrap_or_default()),
            ];
            kv.zpool.init();
            kv.hpool.init();
            kv.spool.init();
            for r in &kv.regions {
                r.init();
            }
        }
        kv.seed = (*kv.hdr).hash_seed;
        kv
    }

    /// SipHash-1-3 over all parts, keyed with the segment's random seed.
    pub fn hash_parts(&self, parts: &[&[u8]]) -> u64 {
        use std::hash::Hasher;
        let mut h = siphasher::sip::SipHasher13::new_with_keys(self.seed[0], self.seed[1]);
        for part in parts {
            h.write(part);
        }
        h.finish()
    }

    pub fn hash_key(&self, key: &[u8]) -> u64 {
        self.hash_parts(&[key])
    }

    /// Hash of a container element: (container id, element key).
    pub fn elem_hash(&self, owner: u64, key: &[u8]) -> u64 {
        self.hash_parts(&[&owner.to_le_bytes(), key])
    }

    fn lock_n(&self, n: u32, exclusive: bool) -> LockGuard {
        let mode = if exclusive {
            pg_sys::LWLockMode::LW_EXCLUSIVE
        } else {
            pg_sys::LWLockMode::LW_SHARED
        };
        unsafe {
            let lock = &raw mut (*self.locks.add(n as usize)).lock;
            pg_sys::LWLockAcquire(lock, mode);
            LockGuard(lock)
        }
    }

    pub fn pool_lock(&self, pool: &Pool, exclusive: bool) -> LockGuard {
        self.lock_n(pool.lock, exclusive)
    }

    pub fn lock(&self, shard: u32, exclusive: bool) -> LockGuard {
        self.lock_n(shard, exclusive)
    }

    pub fn zset_lock(&self, exclusive: bool) -> LockGuard {
        self.lock_n(self.zpool.lock, exclusive)
    }

    pub fn hash_lock(&self, exclusive: bool) -> LockGuard {
        self.lock_n(self.hpool.lock, exclusive)
    }

    pub fn set_lock(&self, exclusive: bool) -> LockGuard {
        self.lock_n(self.spool.lock, exclusive)
    }

    pub fn region(&self, r: RegionKind) -> &Region {
        &self.regions[r.index()]
    }

    /// A region's lock: it guards the region's free list only; block contents
    /// are guarded by the owning key's shard lock.
    pub fn region_lock(&self, r: RegionKind, exclusive: bool) -> LockGuard {
        self.lock_n(self.region(r).lock, exclusive)
    }

    pub fn check_sizes(&self, key: &[u8], val: Option<&[u8]>) {
        if key.len() > self.g.key_max {
            raise(
                PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("pg_kv: key is {} bytes, the limit is {} (pg_kv.max_key_bytes)", key.len(), self.g.key_max),
                None,
            );
        }
        if let Some(val) = val {
            if val.len() > self.g.val_max {
                raise(
                    PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    format!(
                        "pg_kv: value is {} bytes, the limit is {} (pg_kv.max_value_bytes)",
                        val.len(),
                        self.g.val_max
                    ),
                    None,
                );
            }
        }
    }

    pub fn shard_of(&self, hash: u64) -> u32 {
        ((hash >> 32) % self.g.nshards as u64) as u32
    }

    fn home(&self, hash: u64) -> u32 {
        ((hash & 0xffff_ffff) % self.g.slots_per_shard as u64) as u32
    }

    fn next(&self, i: u32) -> u32 {
        if i + 1 == self.g.slots_per_shard {
            0
        } else {
            i + 1
        }
    }

    pub unsafe fn shard(&self, shard: u32) -> *mut Shard {
        self.shards.add(shard as usize)
    }

    pub unsafe fn slot(&self, shard: u32, idx: u32) -> *mut Slot {
        let i = shard as usize * self.g.slots_per_shard as usize + idx as usize;
        self.slots.add(i * self.g.slot_size).cast()
    }

    pub unsafe fn key_of<'a>(&self, s: *mut Slot) -> &'a [u8] {
        std::slice::from_raw_parts((s as *const u8).add(size_of::<Slot>()), (*s).key_len as usize)
    }

    unsafe fn val_ptr(&self, s: *mut Slot) -> *mut u8 {
        (s as *mut u8).add(size_of::<Slot>() + self.g.key_max)
    }

    pub unsafe fn val_of<'a>(&self, s: *mut Slot) -> &'a [u8] {
        std::slice::from_raw_parts(self.val_ptr(s), (*s).val_len as usize)
    }

    pub unsafe fn write_val(&self, s: *mut Slot, val: &[u8]) {
        ptr::copy_nonoverlapping(val.as_ptr(), self.val_ptr(s), val.len());
        (*s).val_len = val.len() as u32;
    }

    /// Reads a fixed-size value (bucket state, sorted-set header). Value bytes
    /// start at an arbitrary offset, hence the unaligned access.
    pub unsafe fn read_val_as<T: Copy>(&self, s: *mut Slot) -> T {
        ptr::read_unaligned(self.val_ptr(s).cast::<T>())
    }

    pub unsafe fn write_val_as<T: Copy>(&self, s: *mut Slot, v: T) {
        self.write_val(s, as_bytes(&v));
    }

    /// Changes a live slot's expiry and keeps the shard's `ttl_count` in step.
    pub unsafe fn set_expiry(&self, shard: u32, s: *mut Slot, expire_at: i64) {
        let sh = self.shard(shard);
        match ((*s).expire_at != 0, expire_at != 0) {
            (false, true) => (*sh).ttl_count += 1,
            (true, false) => (*sh).ttl_count -= 1,
            _ => {}
        }
        (*s).expire_at = expire_at;
    }

    /// Frees whatever the slot's value owns outside the slot (container
    /// elements, the shard's lock count) and turns it back into a plain string
    /// slot. Needs the shard's exclusive lock and takes the container's pool
    /// lock, so callers must not hold a pool lock.
    pub unsafe fn release_value(&self, shard: u32, s: *mut Slot) {
        match (*s).kind {
            KIND_ZSET => {
                let _z = self.zset_lock(true);
                self.zset_free_locked(s);
            }
            KIND_HASH => {
                let _h = self.hash_lock(true);
                let mut lv: ListVal = self.read_val_as(s);
                list::clear(&self.hpool, &mut lv);
                self.write_val_as(s, lv);
            }
            KIND_SET => {
                let _s = self.set_lock(true);
                let mut lv: ListVal = self.read_val_as(s);
                list::clear(&self.spool, &mut lv);
                self.write_val_as(s, lv);
            }
            KIND_LOCK => (*self.shard(shard)).locks -= 1,
            kind => {
                if let Some(r) = RegionKind::of_kind(kind) {
                    let br: BlockRef = self.read_val_as(s);
                    let _r = self.region_lock(r, true);
                    self.region(r).free(br.block);
                }
            }
        }
        (*s).kind = KIND_STRING;
    }

    /// Turns a released (string) slot into a lock and counts it. The caller has
    /// made sure the shard is below its lock quota.
    pub unsafe fn make_lock(&self, shard: u32, s: *mut Slot) {
        (*s).kind = KIND_LOCK;
        (*self.shard(shard)).locks += 1;
    }

    unsafe fn copy_slot(&self, src: *mut Slot, dst: *mut Slot) {
        let hdr = size_of::<Slot>();
        let key_len = (*src).key_len as usize;
        let val_len = (*src).val_len as usize;
        ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, hdr + key_len);
        ptr::copy_nonoverlapping(
            (src as *const u8).add(hdr + self.g.key_max),
            (dst as *mut u8).add(hdr + self.g.key_max),
            val_len,
        );
    }

    /// Needs at least a shared lock on `shard`.
    pub unsafe fn find(&self, shard: u32, hash: u64, key: &[u8]) -> Option<u32> {
        let mut i = self.home(hash);
        loop {
            let s = self.slot(shard, i);
            if (*s).state == EMPTY {
                return None;
            }
            if (*s).hash == hash && self.key_of(s) == key {
                return Some(i);
            }
            i = self.next(i);
        }
    }

    /// Removes the entry at `idx` with backward-shift deletion: later entries of
    /// the probe run are pulled into the hole so lookups never need tombstones.
    /// Needs the exclusive lock.
    pub unsafe fn remove_at(&self, shard: u32, idx: u32) {
        let n = self.g.slots_per_shard;
        let victim = self.slot(shard, idx);
        self.release_value(shard, victim);
        if (*victim).expire_at != 0 {
            (*self.shard(shard)).ttl_count -= 1;
        }
        let mut hole = idx;
        let mut j = idx;
        loop {
            j = self.next(j);
            let sj = self.slot(shard, j);
            if (*sj).state == EMPTY {
                break;
            }
            let home = self.home((*sj).hash);
            let d_home = (j + n - home) % n;
            let d_hole = (j + n - hole) % n;
            if d_home >= d_hole {
                self.copy_slot(sj, self.slot(shard, hole));
                hole = j;
            }
        }
        (*self.slot(shard, hole)).state = EMPTY;
        (*self.shard(shard)).count -= 1;
    }

    /// Removes expired entries among the slots `start..start + count` and
    /// returns (removed, where the next chunk starts, or 0 after the last slot;
    /// the earliest expiry of the live locks seen). Entries shifted backwards
    /// across a chunk boundary by deletions are caught by the next pass. Needs
    /// the exclusive lock.
    unsafe fn purge_range(&self, shard: u32, now: i64, start: u32, count: u32) -> (u64, u32, i64) {
        let n = self.g.slots_per_shard;
        let end = start.saturating_add(count).min(n);
        if (*self.shard(shard)).ttl_count == 0 {
            return (0, 0, i64::MAX);
        }
        let mut removed = 0;
        let mut lock_min = i64::MAX;
        let mut i = start;
        while i < end {
            let s = self.slot(shard, i);
            if (*s).state == LIVE && is_expired(s, now) {
                // remove_at may shift a later entry into slot i, so re-check it.
                self.remove_at(shard, i);
                removed += 1;
            } else {
                if (*s).state == LIVE && (*s).kind == KIND_LOCK {
                    lock_min = lock_min.min((*s).expire_at);
                }
                i += 1;
            }
        }
        if removed > 0 {
            (*self.hdr).expired.fetch_add(removed, Relaxed);
        }
        (removed, if end >= n { 0 } else { end }, lock_min)
    }

    /// One sweeper step: see `purge_range`. Returns where the next chunk starts.
    pub unsafe fn purge_expired_chunk(&self, shard: u32, now: i64, start: u32, count: u32) -> u32 {
        self.purge_range(shard, now, start, count).1
    }

    /// Removes every expired entry of the shard and records the earliest expiry
    /// of the remaining locks. Needs the exclusive lock.
    pub unsafe fn purge_expired(&self, shard: u32, now: i64) -> u64 {
        let (removed, _, lock_min) = self.purge_range(shard, now, 0, self.g.slots_per_shard);
        (*self.shard(shard)).lock_min_expire = lock_min;
        removed
    }

    /// `kv.lock` at its shard's quota: reclaims expired entries, but only when a
    /// lock of the shard may have expired, so repeated refusals do not rescan
    /// the shard. Needs the exclusive lock.
    pub unsafe fn purge_expired_locks_if_due(&self, shard: u32, now: i64) {
        if now >= (*self.shard(shard)).lock_min_expire {
            self.purge_expired(shard, now);
        }
    }

    /// Counts a new or re-timed lock expiry in the shard's lower bound.
    pub unsafe fn note_lock_expiry(&self, shard: u32, expire_at: i64) {
        let sh = self.shard(shard);
        (*sh).lock_min_expire = (*sh).lock_min_expire.min(expire_at);
    }

    /// Makes room for one entry, Redis style: samples up to `EVICTION_SAMPLES`
    /// live entries from a rotating position. If one of them has expired it is
    /// reclaimed (counted as expired); otherwise the least recently used sampled
    /// entry that is not a lock is evicted. Costs O(samples), not O(shard).
    /// Returns false when nothing could be removed (every sampled entry is a
    /// live lock; the lock quota makes that impossible in a full shard).
    unsafe fn evict_one(&self, shard: u32, now: i64) -> bool {
        let sh = self.shard(shard);
        let mut i = (*sh).hand % self.g.slots_per_shard;
        let mut victim: Option<(u32, i64)> = None;
        let mut expired: Option<u32> = None;
        let mut sampled = 0;
        for _ in 0..self.g.slots_per_shard {
            let s = self.slot(shard, i);
            if (*s).state == LIVE {
                if is_expired(s, now) {
                    expired = Some(i);
                    break;
                }
                if (*s).kind != KIND_LOCK {
                    let t = (*s).last_access.load(Relaxed);
                    if victim.map_or(true, |(_, vt)| t < vt) {
                        victim = Some((i, t));
                    }
                }
                sampled += 1;
                if sampled == EVICTION_SAMPLES && victim.is_some() {
                    break;
                }
            }
            i = self.next(i);
        }
        (*sh).hand = self.next(i);
        match (expired, victim) {
            (Some(idx), _) => {
                self.remove_at(shard, idx);
                (*self.hdr).expired.fetch_add(1, Relaxed);
                true
            }
            (None, Some((idx, _))) => {
                self.remove_at(shard, idx);
                (*self.hdr).evictions.fetch_add(1, Relaxed);
                true
            }
            (None, None) => false,
        }
    }

    /// Inserts a key known to be absent and returns its slot index. Needs the
    /// shard's exclusive lock and must not be called with the sorted-set lock
    /// held, since making room may free an evicted sorted set. Fails, leaving
    /// the shard unchanged apart from purged expired entries, when the shard is
    /// full and nothing in it can be evicted.
    pub unsafe fn insert_new(
        &self,
        shard: u32,
        hash: u64,
        key: &[u8],
        val: &[u8],
        kind: u32,
        expire_at: i64,
        now: i64,
    ) -> Result<u32, KvError> {
        let sh = self.shard(shard);
        if kind == KIND_LOCK && (*sh).locks >= self.g.lock_cap_per_shard {
            return Err(KvError::LockQuota);
        }
        if (*sh).count >= self.g.cap_per_shard && !self.evict_one(shard, now) {
            return Err(KvError::ShardFull);
        }
        let mut i = self.home(hash);
        while (*self.slot(shard, i)).state != EMPTY {
            i = self.next(i);
        }
        let s = self.slot(shard, i);
        (*s).state = LIVE;
        (*s).kind = kind;
        if kind == KIND_LOCK {
            (*sh).locks += 1;
            self.note_lock_expiry(shard, expire_at);
        }
        (*s).key_len = key.len() as u32;
        (*s).hash = hash;
        (*s).expire_at = 0; // the slot may hold a stale expiry from its previous entry
        self.set_expiry(shard, s, expire_at);
        (*s).last_access.store(now, Relaxed);
        ptr::copy_nonoverlapping(key.as_ptr(), (s as *mut u8).add(size_of::<Slot>()), key.len());
        self.write_val(s, val);
        (*sh).count += 1;
        Ok(i)
    }

    /// `set`: stores a string, replacing a value of any kind and its TTL, except
    /// a live lock.
    pub unsafe fn upsert_string(
        &self,
        shard: u32,
        hash: u64,
        key: &[u8],
        val: &[u8],
        expire_at: i64,
        now: i64,
    ) -> Result<u32, KvError> {
        self.upsert_value(shard, hash, key, val, KIND_STRING, expire_at, now)
    }

    /// Stores a plain value of `kind` (string, bytes, json), replacing a value
    /// of any kind and its TTL, except a live lock.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn upsert_value(
        &self,
        shard: u32,
        hash: u64,
        key: &[u8],
        val: &[u8],
        kind: u32,
        expire_at: i64,
        now: i64,
    ) -> Result<u32, KvError> {
        match self.find(shard, hash, key) {
            Some(i) => {
                let s = self.slot(shard, i);
                if (*s).kind == KIND_LOCK && !is_expired(s, now) {
                    return Err(KvError::Locked);
                }
                self.release_value(shard, s);
                self.write_val(s, val);
                (*s).kind = kind;
                self.set_expiry(shard, s, expire_at);
                (*s).last_access.store(now, Relaxed);
                Ok(i)
            }
            None => self.insert_new(shard, hash, key, val, kind, expire_at, now),
        }
    }

    /// Empties the shard, freeing any sorted sets in it. Needs the exclusive lock.
    pub unsafe fn clear_shard(&self, shard: u32) -> u32 {
        for i in 0..self.g.slots_per_shard {
            let s = self.slot(shard, i);
            if (*s).state == LIVE {
                self.release_value(shard, s);
                (*s).state = EMPTY;
            }
        }
        let sh = self.shard(shard);
        let removed = (*sh).count;
        (*sh).count = 0;
        (*sh).ttl_count = 0;
        (*sh).locks = 0;
        (*sh).lock_min_expire = 0;
        removed
    }
}
