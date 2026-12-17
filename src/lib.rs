//! pg_kv: a Redis-style key/value cache that lives in PostgreSQL shared memory.
//!
//! Entries are not stored in tables, so there is no WAL, no MVCC row versions and
//! nothing for VACUUM to clean up. The trade-offs are deliberate and cache-like:
//! writes are not transactional, the cache is empty after a restart, and standbys
//! keep their own independent cache.
//!
//! Besides strings and counters, keys can hold token buckets (`kv.rate_limit`)
//! and sorted sets (`kv.zadd`, `kv.zrank`, ...). See `store.rs` for the layout.

mod bitmap;
mod bloom;
mod bucket;
mod cms;
mod cuckoo;
mod hash;
mod hll;
mod list;
mod lock;
mod pool;
mod region;
mod set;
mod topk;
mod store;
mod zset;

use pgrx::bgworkers::{BackgroundWorker, BackgroundWorkerBuilder, SignalWakeFlags};
use pgrx::guc::{GucContext, GucFlags, GucRegistry, GucSetting};
use pgrx::pg_sys;
use pgrx::prelude::*;
use std::ffi::CStr;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use lock::SetCond;
use list::ListVal;
use pool::Pool;
use region::{BlockRef, RegionKind, N_REGIONS};
use store::{
    as_bytes, clock, is_expired, raise, Geometry, Kv, KvError, Limits, EMPTY, KIND_BUCKET, KIND_HASH, KIND_LOCK,
    KIND_BITMAP, KIND_BLOOM, KIND_BYTES, KIND_CMS, KIND_CUCKOO, KIND_HLL, KIND_JSON, KIND_MAX, KIND_SET, KIND_STRING, KIND_TOPK, KIND_ZSET, LIVE,
};
use PgSqlErrorCode::*;
use zset::ZsetVal;

::pgrx::pg_module_magic!(name, version);

static MAX_ENTRIES: GucSetting<i32> = GucSetting::<i32>::new(65536);
static MAX_KEY_BYTES: GucSetting<i32> = GucSetting::<i32>::new(128);
static MAX_VALUE_BYTES: GucSetting<i32> = GucSetting::<i32>::new(512);
static SHARDS: GucSetting<i32> = GucSetting::<i32>::new(64);
static SWEEP_INTERVAL_MS: GucSetting<i32> = GucSetting::<i32>::new(1000);
static MAX_ZSET_MEMBERS: GucSetting<i32> = GucSetting::<i32>::new(100_000);
static MAX_MEMBER_BYTES: GucSetting<i32> = GucSetting::<i32>::new(64);
static LOCK_SHARD_PERCENT: GucSetting<i32> = GucSetting::<i32>::new(50);
static MAX_HASH_FIELDS: GucSetting<i32> = GucSetting::<i32>::new(50_000);
static MAX_HASH_FIELD_BYTES: GucSetting<i32> = GucSetting::<i32>::new(64);
static MAX_HASH_VALUE_BYTES: GucSetting<i32> = GucSetting::<i32>::new(256);
static MAX_SET_MEMBERS: GucSetting<i32> = GucSetting::<i32>::new(100_000);
static MAX_SET_MEMBER_BYTES: GucSetting<i32> = GucSetting::<i32>::new(64);
// Probabilistic structures (decision D8): each type has its own region, off
// (0) by default; a restart is needed to change its size.
static MAX_HYPERLOGLOGS: GucSetting<i32> = GucSetting::<i32>::new(0);
static MAX_BLOOM_FILTERS: GucSetting<i32> = GucSetting::<i32>::new(0);
static BLOOM_FILTER_BYTES: GucSetting<i32> = GucSetting::<i32>::new(16384);
static MAX_CUCKOO_FILTERS: GucSetting<i32> = GucSetting::<i32>::new(0);
static CUCKOO_FILTER_BYTES: GucSetting<i32> = GucSetting::<i32>::new(16384);
static MAX_COUNT_MIN_SKETCHES: GucSetting<i32> = GucSetting::<i32>::new(0);
static COUNT_MIN_SKETCH_BYTES: GucSetting<i32> = GucSetting::<i32>::new(65536);
static MAX_TOPK: GucSetting<i32> = GucSetting::<i32>::new(0);
static TOPK_BYTES: GucSetting<i32> = GucSetting::<i32>::new(65536);
static MAX_TOPK_ITEM_BYTES: GucSetting<i32> = GucSetting::<i32>::new(64);
static MAX_BITMAPS: GucSetting<i32> = GucSetting::<i32>::new(0);
static BITMAP_BYTES: GucSetting<i32> = GucSetting::<i32>::new(131072);

const SHMEM_NAME: &CStr = c"pg_kv";
const PRELOAD_HINT: &str =
    "Add pg_kv to shared_preload_libraries in postgresql.conf and restart PostgreSQL.";

fn geometry() -> Geometry {
    Geometry::new(&Limits {
        max_entries: MAX_ENTRIES.get(),
        key_max: MAX_KEY_BYTES.get(),
        val_max: MAX_VALUE_BYTES.get(),
        shards: SHARDS.get(),
        zset_members: MAX_ZSET_MEMBERS.get(),
        member_max: MAX_MEMBER_BYTES.get(),
        lock_percent: LOCK_SHARD_PERCENT.get(),
        hash_fields: MAX_HASH_FIELDS.get(),
        hash_field_max: MAX_HASH_FIELD_BYTES.get(),
        hash_value_max: MAX_HASH_VALUE_BYTES.get(),
        set_members: MAX_SET_MEMBERS.get(),
        set_member_max: MAX_SET_MEMBER_BYTES.get(),
        regions: [
            (MAX_HYPERLOGLOGS.get(), hll::BYTES),
            (MAX_BLOOM_FILTERS.get(), BLOOM_FILTER_BYTES.get() as usize),
            (MAX_CUCKOO_FILTERS.get(), CUCKOO_FILTER_BYTES.get() as usize),
            (MAX_COUNT_MIN_SKETCHES.get(), COUNT_MIN_SKETCH_BYTES.get() as usize),
            (MAX_TOPK.get(), TOPK_BYTES.get() as usize),
            // The header sits in front of pg_kv.bitmap_bytes data bytes.
            (MAX_BITMAPS.get(), BITMAP_BYTES.get() as usize + bitmap::HEADER),
        ],
    })
}

/// Filled in by the shmem startup hook in the postmaster and inherited by every
/// forked backend.
static mut KV: Option<Kv> = None;

fn kv() -> Kv {
    match unsafe { KV } {
        Some(kv) => kv,
        None => raise(
            ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
            "pg_kv is not loaded: its shared memory was not set up at server start",
            Some(PRELOAD_HINT),
        ),
    }
}

fn now() -> i64 {
    clock()
}

fn interval_to_micros(ttl: &Interval) -> i64 {
    let micros = ttl.as_micros();
    if micros <= 0 {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: interval must be positive", None);
    }
    micros.min(i64::MAX as i128) as i64
}

/// Runs `f` on the live sorted set stored under `key` with the shard lock and the
/// sorted-set lock held in shared mode. Returns None when the key is missing.
fn zset_read<R>(key: &str, f: impl FnOnce(&Kv, &ZsetVal) -> R) -> Option<R> {
    let kv = kv();
    let key = key.as_bytes();
    if key.len() > kv.g.key_max {
        return None;
    }
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let now = now();
    let result: Result<Option<R>, KvError> = {
        let _g = kv.lock(shard, false);
        unsafe {
            match kv.find(shard, hash, key) {
                Some(i) if !is_expired(kv.slot(shard, i), now) => {
                    let s = kv.slot(shard, i);
                    if (*s).kind != KIND_ZSET {
                        Err(KvError::WrongType)
                    } else {
                        (*s).last_access.store(now, Relaxed);
                        let zv: ZsetVal = kv.read_val_as(s);
                        let _z = kv.zset_lock(false);
                        Ok(Some(f(&kv, &zv)))
                    }
                }
                _ => Ok(None),
            }
        }
    };
    result.unwrap_or_else(|e| e.raise())
}

/// Shared body of zadd and zincrby: creates the sorted set if needed, then adds
/// the member or updates its score with `f`.
fn zset_upsert(key: &str, member: &str, f: impl FnOnce(Option<f64>) -> f64) -> (bool, f64) {
    let kv = kv();
    let (key, member) = (key.as_bytes(), member.as_bytes());
    kv.check_sizes(key, None);
    kv.check_member(member);
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let now = now();
    let result: Result<(bool, f64), KvError> = {
        let _g = kv.lock(shard, true);
        unsafe {
            // Find or create the set's slot before taking the sorted-set lock:
            // making room for a new key may evict (and free) another sorted set.
            let slot = match kv.find(shard, hash, key) {
                Some(i) => {
                    let s = kv.slot(shard, i);
                    if is_expired(s, now) {
                        kv.release_value(shard, s);
                        kv.set_expiry(shard, s, 0);
                        kv.write_val_as(s, ZsetVal::new(kv.new_zid()));
                        (*s).kind = KIND_ZSET;
                        Ok(i)
                    } else if (*s).kind != KIND_ZSET {
                        Err(KvError::WrongType)
                    } else {
                        Ok(i)
                    }
                }
                None => {
                    let zv = ZsetVal::new(kv.new_zid());
                    kv.insert_new(shard, hash, key, as_bytes(&zv), KIND_ZSET, 0, now)
                }
            };
            slot.and_then(|i| {
                let s = kv.slot(shard, i);
                let mut zv: ZsetVal = kv.read_val_as(s);
                let r = {
                    let _z = kv.zset_lock(true);
                    kv.zset_upsert(&mut zv, member, f)
                };
                kv.write_val_as(s, zv);
                (*s).last_access.store(now, Relaxed);
                if zv.count == 0 {
                    // The set was just created but the member could not be added.
                    kv.remove_at(shard, i);
                }
                r
            })
        }
    };
    result.unwrap_or_else(|e| e.raise())
}

/// Runs `f` on the live container of `kind` stored under `key`, with the shard
/// lock and the container's pool lock held in shared mode. Returns None when
/// the key is missing or expired; raises WRONGTYPE for another kind.
fn list_read<R>(
    key: &str,
    kind: u32,
    pool: impl FnOnce(&Kv) -> Pool,
    f: impl FnOnce(&Kv, &ListVal) -> Result<R, KvError>,
) -> Option<R> {
    let kv = kv();
    let key = key.as_bytes();
    if key.len() > kv.g.key_max {
        return None;
    }
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let now = now();
    let pool = pool(&kv);
    let result: Result<Option<R>, KvError> = {
        let _g = kv.lock(shard, false);
        unsafe {
            match kv.find(shard, hash, key) {
                Some(i) if !is_expired(kv.slot(shard, i), now) => {
                    let s = kv.slot(shard, i);
                    if (*s).kind != kind {
                        Err(KvError::WrongType)
                    } else {
                        (*s).last_access.store(now, Relaxed);
                        let lv: ListVal = kv.read_val_as(s);
                        let _p = kv.pool_lock(&pool, false);
                        f(&kv, &lv).map(Some)
                    }
                }
                _ => Ok(None),
            }
        }
    };
    result.unwrap_or_else(|e| e.raise())
}

/// Runs `f` on the container of `kind` stored under `key` with the shard lock
/// and the pool lock held exclusively. With `create`, a missing or expired key
/// becomes a new empty container first; without, `f` is not called and the
/// result is None. A container left empty is deleted, as in Redis, so a failed
/// first insert leaves nothing behind. Errors are raised after the locks drop.
fn list_write<R>(
    key: &str,
    kind: u32,
    create: bool,
    pool: impl FnOnce(&Kv) -> Pool,
    f: impl FnOnce(&Kv, &mut ListVal) -> Result<R, KvError>,
) -> Option<R> {
    let kv = kv();
    let key = key.as_bytes();
    if create {
        kv.check_sizes(key, None);
    } else if key.len() > kv.g.key_max {
        return None;
    }
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let now = now();
    let pool = pool(&kv);
    let result: Result<Option<R>, KvError> = {
        let _g = kv.lock(shard, true);
        unsafe {
            // Find or create the slot before taking the pool lock: making room
            // for a new key may evict (and free) another container.
            let slot = match kv.find(shard, hash, key) {
                Some(i) if !is_expired(kv.slot(shard, i), now) => {
                    if (*kv.slot(shard, i)).kind != kind {
                        Err(KvError::WrongType)
                    } else {
                        Ok(Some(i))
                    }
                }
                Some(i) if create => {
                    let s = kv.slot(shard, i);
                    kv.release_value(shard, s);
                    kv.set_expiry(shard, s, 0);
                    kv.write_val_as(s, ListVal::new(pool.new_owner()));
                    (*s).kind = kind;
                    Ok(Some(i))
                }
                None if create => {
                    let lv = ListVal::new(pool.new_owner());
                    kv.insert_new(shard, hash, key, as_bytes(&lv), kind, 0, now).map(Some)
                }
                _ => Ok(None),
            };
            match slot {
                Err(e) => Err(e),
                Ok(None) => Ok(None),
                Ok(Some(i)) => {
                    let s = kv.slot(shard, i);
                    let mut lv: ListVal = kv.read_val_as(s);
                    let r = {
                        let _p = kv.pool_lock(&pool, true);
                        f(&kv, &mut lv)
                    };
                    kv.write_val_as(s, lv);
                    (*s).last_access.store(now, Relaxed);
                    if lv.count == 0 {
                        kv.remove_at(shard, i);
                    }
                    r.map(Some)
                }
            }
        }
    };
    result.unwrap_or_else(|e| e.raise())
}

fn hpool(kv: &Kv) -> Pool {
    kv.hpool
}

fn spool(kv: &Kv) -> Pool {
    kv.spool
}

/// Stores `val` as a plain value of `kind` under `key` (see `kv.set`).
fn set_value(key: &str, val: &[u8], kind: u32, ttl: Option<Interval>) {
    let kv = kv();
    let key = key.as_bytes();
    kv.check_sizes(key, Some(val));
    let ttl_us = ttl.as_ref().map(interval_to_micros);
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let result = {
        let _g = kv.lock(shard, true);
        let now = now();
        let expire_at = ttl_us.map_or(0, |t| now.saturating_add(t));
        unsafe { kv.upsert_value(shard, hash, key, val, kind, expire_at, now) }
    };
    result.unwrap_or_else(|e| e.raise());
    unsafe { (*kv.hdr).sets.fetch_add(1, Relaxed) };
}

/// Reads the plain value of `kind` under `key`: None when missing or expired,
/// WRONGTYPE for another kind. Counts a hit or a miss.
fn get_value(key: &str, kind: u32) -> Option<Vec<u8>> {
    let kv = kv();
    let key = key.as_bytes();
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let result: Result<Option<Vec<u8>>, KvError> = if key.len() > kv.g.key_max {
        Ok(None)
    } else {
        let _g = kv.lock(shard, false);
        let now = now();
        unsafe {
            match kv.find(shard, hash, key) {
                Some(i) if !is_expired(kv.slot(shard, i), now) => {
                    let s = kv.slot(shard, i);
                    if (*s).kind != kind {
                        Err(KvError::WrongType)
                    } else {
                        (*s).last_access.store(now, Relaxed);
                        Ok(Some(kv.val_of(s).to_vec()))
                    }
                }
                _ => Ok(None),
            }
        }
    };
    let value = result.unwrap_or_else(|e| e.raise());
    let counter = unsafe { if value.is_some() { &(*kv.hdr).hits } else { &(*kv.hdr).misses } };
    counter.fetch_add(1, Relaxed);
    value
}

/// Parses `text` as jsonb and returns its canonical text (`jsonb_out`), the
/// form `kv.set_jsonb` stores. Raises 22P02 for invalid JSON. Holds no lock.
fn canonical_jsonb(text: &str) -> String {
    let c = std::ffi::CString::new(text).unwrap_or_else(|_| {
        raise(ERRCODE_UNTRANSLATABLE_CHARACTER, "pg_kv: jsonb text must not contain a NUL byte", None)
    });
    unsafe {
        let datum = pg_sys::OidInputFunctionCall(
            pg_sys::Oid::from(pg_sys::F_JSONB_IN),
            c.as_ptr().cast_mut(),
            pg_sys::JSONBOID,
            -1,
        );
        let out = pg_sys::OidOutputFunctionCall(pg_sys::Oid::from(pg_sys::F_JSONB_OUT), datum);
        let s = CStr::from_ptr(out).to_string_lossy().into_owned();
        pg_sys::pfree(out.cast());
        s
    }
}

/// Raises 55000 when the structure type `r` is disabled (its region has no
/// blocks).
fn check_region_enabled(kv: &Kv, r: RegionKind) {
    if !kv.region(r).enabled() {
        raise(
            ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
            format!("pg_kv: {} structures are disabled ({} = 0)", r.name(), r.guc()),
            Some(&format!("Set {} above 0 and restart PostgreSQL.", r.guc())),
        );
    }
}

/// Runs `f` on the block of the live structure of type `r` stored under
/// `key`, with the key's shard lock held shared. None when the key is missing
/// or expired; WRONGTYPE for another kind. Raises after the lock is released.
fn block_read<R>(key: &str, r: RegionKind, f: impl FnOnce(&[u8]) -> Result<R, KvError>) -> Option<R> {
    let kv = kv();
    check_region_enabled(&kv, r);
    let key = key.as_bytes();
    if key.len() > kv.g.key_max {
        return None;
    }
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let result: Result<Option<R>, KvError> = {
        let _g = kv.lock(shard, false);
        let now = now();
        unsafe {
            match kv.find(shard, hash, key) {
                Some(i) if !is_expired(kv.slot(shard, i), now) => {
                    let s = kv.slot(shard, i);
                    if (*s).kind != r.kind() {
                        Err(KvError::WrongType)
                    } else {
                        (*s).last_access.store(now, Relaxed);
                        let br: BlockRef = kv.read_val_as(s);
                        f(kv.region(r).block_ref(br.block)).map(Some)
                    }
                }
                _ => Ok(None),
            }
        }
    };
    result.unwrap_or_else(|e| e.raise())
}

/// Runs `f(block, created)` on the structure of type `r` stored under `key`,
/// with the key's shard lock held exclusively. With `create`, a missing or
/// expired key first gets a new zeroed block, initialized by `create`; without
/// it, `f` is not called and the result is None. With `reserve`, a live key
/// of any kind is `KeyExists` (42710). A full region is 54000: no
/// live structure is evicted or overwritten to make room. If `f` fails on a
/// structure created by this call, the key is removed again. Errors are raised
/// after the lock is released.
fn block_write<R>(
    key: &str,
    r: RegionKind,
    create: Option<&dyn Fn(&mut [u8])>,
    reserve: bool,
    f: impl FnOnce(&mut [u8], bool) -> Result<R, KvError>,
) -> Option<R> {
    let kv = kv();
    check_region_enabled(&kv, r);
    let key = key.as_bytes();
    if create.is_some() {
        kv.check_sizes(key, None);
    } else if key.len() > kv.g.key_max {
        return None;
    }
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let region = *kv.region(r);
    let result: Result<Option<R>, KvError> = {
        let _g = kv.lock(shard, true);
        let now = now();
        unsafe {
            let found = kv.find(shard, hash, key);
            let slot = match found {
                Some(i) if !is_expired(kv.slot(shard, i), now) => {
                    if reserve {
                        Err(KvError::KeyExists)
                    } else if (*kv.slot(shard, i)).kind != r.kind() {
                        Err(KvError::WrongType)
                    } else {
                        Ok(Some((i, false)))
                    }
                }
                _ => match create {
                    None => Ok(None),
                    Some(init) => {
                        // Release the expired value first (it may free a block
                        // of this very region), then take a block. The region
                        // lock is not held across insert_new, which may evict
                        // (and free) another structure.
                        if let Some(i) = found {
                            kv.release_value(shard, kv.slot(shard, i));
                        }
                        let block = {
                            let _r = kv.region_lock(r, true);
                            region.alloc()
                        };
                        match block {
                            None => {
                                if let Some(i) = found {
                                    kv.remove_at(shard, i);
                                }
                                Err(KvError::RegionFull(r))
                            }
                            Some(b) => {
                                init(region.block_mut(b));
                                let val = BlockRef::new(b);
                                match found {
                                    Some(i) => {
                                        let s = kv.slot(shard, i);
                                        kv.set_expiry(shard, s, 0);
                                        kv.write_val_as(s, val);
                                        (*s).kind = r.kind();
                                        Ok(Some((i, true)))
                                    }
                                    None => match kv.insert_new(shard, hash, key, as_bytes(&val), r.kind(), 0, now) {
                                        Ok(i) => Ok(Some((i, true))),
                                        Err(e) => {
                                            let _r = kv.region_lock(r, true);
                                            region.free(b);
                                            Err(e)
                                        }
                                    },
                                }
                            }
                        }
                    }
                },
            };
            match slot {
                Err(e) => Err(e),
                Ok(None) => Ok(None),
                Ok(Some((i, created))) => {
                    let s = kv.slot(shard, i);
                    (*s).last_access.store(now, Relaxed);
                    let br: BlockRef = kv.read_val_as(s);
                    let res = f(region.block_mut(br.block), created);
                    if res.is_err() && created {
                        kv.remove_at(shard, i);
                    }
                    res.map(Some)
                }
            }
        }
    };
    result.unwrap_or_else(|e| e.raise())
}

/// Union of the HyperLogLogs under `keys` (one byte per register); missing
/// keys count as empty. Each key is read under its own shard lock in turn, so
/// the union is not one atomic snapshot of all keys.
fn hll_union(keys: impl IntoIterator<Item = Option<String>>) -> Box<[u8; hll::REGISTERS]> {
    let mut acc = Box::new([0u8; hll::REGISTERS]);
    for key in keys {
        let key = key.unwrap_or_else(|| null_argument("key"));
        block_read(&key, RegionKind::Hll, |regs| {
            hll::merge_into(&mut acc, regs);
            Ok(())
        });
    }
    acc
}

fn null_argument(what: &str) -> ! {
    raise(ERRCODE_NULL_VALUE_NOT_ALLOWED, format!("pg_kv: {what} must not be NULL"), None)
}

/// Validates `kv.bf_reserve`'s parameters against a block of `block` bytes;
/// returns the capacity.
fn check_bloom_params(error_rate: f64, capacity: i64, block: usize) -> u64 {
    if !(error_rate > 0.0 && error_rate < 1.0) {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: error_rate must be between 0 and 1 (exclusive)", None);
    }
    if capacity < 1 {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: capacity must be at least 1", None);
    }
    let capacity = capacity as u64;
    let needed = bloom::needed_bytes(error_rate, capacity);
    if needed > block as u64 {
        raise(
            ERRCODE_PROGRAM_LIMIT_EXCEEDED,
            format!(
                "pg_kv: a Bloom filter for {capacity} items at error rate {error_rate} needs {needed} bytes; pg_kv.bloom_filter_bytes is {block}"
            ),
            Some(&format!(
                "At this error rate a filter holds at most {} items; raise pg_kv.bloom_filter_bytes (requires a restart) or the error rate.",
                bloom::max_capacity(error_rate, block)
            )),
        );
    }
    capacity
}

/// Adds `items` in order to the Bloom filter under `key`, creating a default
/// one (1 % error, as many items as a block holds) when it is missing.
fn bf_add_all(key: &str, items: &[&str]) -> Vec<bool> {
    let kv = kv();
    check_region_enabled(&kv, RegionKind::Bloom);
    let block = kv.region(RegionKind::Bloom).g.block_size;
    let capacity = bloom::max_capacity(bloom::DEFAULT_ERROR_RATE, block).max(1);
    let init = move |b: &mut [u8]| bloom::init(b, bloom::DEFAULT_ERROR_RATE, capacity);
    block_write(key, RegionKind::Bloom, Some(&init), false, |b, _| {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            match bloom::add(b, item.as_bytes()) {
                bloom::Added::New => out.push(true),
                bloom::Added::Present => out.push(false),
                // block_write removes a filter this call created.
                bloom::Added::Full => return Err(KvError::AtCapacity(RegionKind::Bloom, bloom::header(b).capacity)),
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// Adds `item` to the Cuckoo filter under `key` (`nx`: only if it is not
/// there yet), creating a default one (as many items as a block holds) when
/// it is missing. False only for `nx` and an item already present.
fn cf_add_one(key: &str, item: &str, nx: bool) -> bool {
    let kv = kv();
    check_region_enabled(&kv, RegionKind::Cuckoo);
    let capacity = cuckoo::max_capacity(kv.region(RegionKind::Cuckoo).g.block_size).max(1);
    let init = move |b: &mut [u8]| cuckoo::init(b, capacity);
    block_write(key, RegionKind::Cuckoo, Some(&init), false, |b, _| match cuckoo::add(b, item.as_bytes(), nx) {
        cuckoo::Added::Added => Ok(true),
        cuckoo::Added::Present => Ok(false),
        // block_write removes a filter this call created.
        cuckoo::Added::Full => Err(KvError::AtCapacity(RegionKind::Cuckoo, cuckoo::header(b).capacity)),
        cuckoo::Added::NoSlot => Err(KvError::NoFreeSlot(RegionKind::Cuckoo, cuckoo::header(b).items)),
    })
    .unwrap_or(false)
}

/// Creates an empty `width` x `depth` Count-Min sketch under `key`: 22023 for
/// a zero dimension, 54000 when it does not fit a block, 42710 when the key
/// exists.
fn cms_create(key: &str, width: u64, depth: u64) {
    let kv = kv();
    check_region_enabled(&kv, RegionKind::CountMin);
    let block = kv.region(RegionKind::CountMin).g.block_size;
    if width < 1 || depth < 1 {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: width and depth must be at least 1", None);
    }
    let needed = cms::needed_bytes(width, depth);
    if needed > block as u64 {
        raise(
            ERRCODE_PROGRAM_LIMIT_EXCEEDED,
            format!(
                "pg_kv: a {width} x {depth} Count-Min sketch needs {needed} bytes; pg_kv.count_min_sketch_bytes is {block}"
            ),
            Some(&format!(
                "A block holds {} counters (width x depth); raise pg_kv.count_min_sketch_bytes (requires a restart) or reduce the dimensions.",
                (block - cms::HEADER) / 4
            )),
        );
    }
    // Both fit in u32: width x depth x 4 bytes fit a block of at most 64 MiB.
    let (w, d) = (width as u32, depth as u32);
    let init = move |b: &mut [u8]| cms::init(b, w, d);
    block_write(key, RegionKind::CountMin, Some(&init), true, |_, _| Ok(()));
}

/// Adds each `(item, increment)` in order to the Top-K under `key`; one
/// expelled item (or None) per pair. 42704 when the key does not exist, 54000
/// for an item longer than the structure's item size.
fn topk_add_all(key: &str, items: &[(&str, u32)]) -> Vec<Option<String>> {
    let kv = kv();
    check_region_enabled(&kv, RegionKind::Topk);
    let r = block_write(key, RegionKind::Topk, None, false, |b, _| {
        let max = topk::header(b).item_bytes as usize;
        if let Some((item, _)) = items.iter().find(|(i, _)| i.len() > max) {
            return Err(KvError::ItemTooLong(RegionKind::Topk, item.len(), max));
        }
        Ok(items.iter().map(|(item, by)| topk::add(b, item.as_bytes(), *by)).collect::<Vec<_>>())
    });
    let Some(expelled) = r else {
        raise(
            ERRCODE_UNDEFINED_OBJECT,
            "pg_kv: Top-K does not exist",
            Some("Create it with kv.topk_reserve."),
        )
    };
    expelled
        .into_iter()
        .map(|e| e.map(|v| String::from_utf8(v).unwrap_or_else(|_| KvError::BadEncoding.raise())))
        .collect()
}

/// Data bytes of every bitmap (`pg_kv.bitmap_bytes`).
fn bitmap_bytes() -> usize {
    BITMAP_BYTES.get() as usize
}

/// A bit offset argument: 22023 when negative.
fn bit_offset(offset: i64) -> u64 {
    u64::try_from(offset).unwrap_or_else(|_| {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: bit offset must not be negative", None)
    })
}

/// `kv.bitcount` / `kv.bitpos` unit: true for 'bit', false for 'byte'.
fn bit_unit(unit: &str) -> bool {
    match unit.to_ascii_lowercase().as_str() {
        "byte" => false,
        "bit" => true,
        _ => raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: unit must be 'byte' or 'bit'", None),
    }
}

/// The SQL name of a value kind, as `kv.stats_by_type()` reports it.
fn kind_name(kind: u32) -> &'static str {
    match kind {
        KIND_STRING => "string",
        KIND_BUCKET => "rate_limit",
        KIND_ZSET => "sorted_set",
        KIND_LOCK => "lock",
        KIND_HASH => "hash",
        KIND_SET => "set",
        KIND_BYTES => "bytea",
        KIND_JSON => "jsonb",
        KIND_HLL => "hyperloglog",
        KIND_BLOOM => "bloom",
        KIND_CUCKOO => "cuckoo",
        KIND_CMS => "count_min",
        KIND_TOPK => "topk",
        KIND_BITMAP => "bitmap",
        _ => "unknown",
    }
}

/// Bytes held by live data: occupied slots, pool nodes and region blocks in
/// use. Indexes, headers and free slots, nodes and blocks are the rest of
/// `memory_total`.
fn memory_used(kv: &Kv, entries: i64, zset: i64, hash: i64, set: i64, blocks: &[i64; N_REGIONS]) -> i64 {
    entries * kv.g.slot_size as i64
        + zset * kv.g.zpool.node_size as i64
        + hash * kv.g.hpool.node_size as i64
        + set * kv.g.spool.node_size as i64
        + blocks.iter().zip(&kv.regions).map(|(&n, r)| n * r.g.block_size as i64).sum::<i64>()
}

/// Blocks in use in every region, each read under its region lock.
fn region_used(kv: &Kv) -> [i64; N_REGIONS] {
    std::array::from_fn(|i| {
        let r = RegionKind::ALL[i];
        let _r = kv.region_lock(r, false);
        unsafe { kv.region(r).used() as i64 }
    })
}

fn timestamptz(ts: i64) -> Option<TimestampWithTimeZone> {
    TimestampWithTimeZone::try_from(ts).ok()
}

fn rate_limit_core(key: &str, capacity: i32, per: Interval, cost: i32) -> bucket::RateLimit {
    if capacity < 1 {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: capacity must be at least 1", None);
    }
    if cost < 0 || cost > capacity {
        raise(
            ERRCODE_INVALID_PARAMETER_VALUE,
            format!("pg_kv: cost must be between 0 and capacity ({capacity})"),
            None,
        );
    }
    let per_us = interval_to_micros(&per);
    let kv = kv();
    let key = key.as_bytes();
    kv.check_sizes(key, None);
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let now = now();
    let rate_per_us = capacity as f64 / per_us as f64;
    let result = {
        let _g = kv.lock(shard, true);
        unsafe { kv.take_tokens(shard, hash, key, capacity as f64, rate_per_us, cost as f64, now) }
    };
    result.unwrap_or_else(|e| e.raise())
}

fn micros_to_ms(us: i64) -> i64 {
    (us + 999) / 1000
}

/// Runs `f` on `key`'s shard under its exclusive lock, with `now` read after the
/// lock is held, and raises any `KvError` once the lock is released.
fn with_key_locked<R>(key: &[u8], f: impl FnOnce(&Kv, u32, u64, i64) -> Result<R, KvError>) -> R {
    let kv = kv();
    let hash = kv.hash_key(key);
    let shard = kv.shard_of(hash);
    let result = {
        let _g = kv.lock(shard, true);
        f(&kv, shard, hash, now())
    };
    result.unwrap_or_else(|e| e.raise())
}

/// Shared body of set_nx, set_xx and lock.
fn set_cond_core(key: &str, value: &str, ttl: Option<Interval>, cond: SetCond, lock: bool) -> bool {
    let kv = kv();
    let (key, val) = (key.as_bytes(), value.as_bytes());
    kv.check_sizes(key, Some(val));
    let ttl_us = ttl.as_ref().map(interval_to_micros);
    let done = with_key_locked(key, |kv, shard, hash, now| unsafe {
        let expire_at = ttl_us.map_or(0, |t| now.saturating_add(t));
        kv.set_cond(shard, hash, key, val, expire_at, now, cond, lock)
    });
    if done {
        unsafe { (*kv.hdr).sets.fetch_add(1, Relaxed) };
    }
    done
}

/// Validates a lock token: non-empty and within pg_kv.max_value_bytes.
fn check_token(kv: &Kv, key: &[u8], token: &str) {
    if token.is_empty() {
        raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: lock token must not be empty", None);
    }
    kv.check_sizes(key, Some(token.as_bytes()));
}

/// `kv.verify()` holds every shard lock at once to cross-check pool totals;
/// PostgreSQL lets a backend hold at most 200 LWLocks (MAX_SIMUL_LWLOCKS).
const VERIFY_GLOBAL_MAX_SHARDS: u32 = 150;

/// What `kv.verify()` adds up across shards.
#[derive(Default)]
struct Accounting {
    live: i64,
    zset_elements: u64,
    hash_elements: u64,
    set_elements: u64,
    /// (kind, container id): ids are unique per element pool, not across pools.
    owners: std::collections::HashSet<(u32, u64)>,
    duplicate_owner: bool,
    /// Keys per region type, and the (region, block) pairs they own.
    region_keys: [u64; N_REGIONS],
    blocks: std::collections::HashSet<(usize, u32)>,
}

impl Accounting {
    fn owner(&mut self, kind: u32, id: u64) {
        if !self.owners.insert((kind, id)) {
            self.duplicate_owner = true;
        }
    }
}

/// Checks one shard (its lock held, at least shared) and every container in
/// it; adds to `acc`. Returns the first problem found.
unsafe fn verify_shard(kv: &Kv, shard: u32, acc: &mut Accounting) -> Option<String> {
    let (mut live, mut with_ttl, mut locks) = (0u32, 0u32, 0u32);
    let mut lock_min = i64::MAX;
    for i in 0..kv.g.slots_per_shard {
        let s = kv.slot(shard, i);
        if (*s).state == EMPTY {
            continue;
        }
        if (*s).state != LIVE {
            return Some(format!("slot {i} has an unknown state {}", (*s).state));
        }
        live += 1;
        if (*s).kind > KIND_MAX {
            return Some(format!("slot {i} has an unknown kind {}", (*s).kind));
        }
        if (*s).kind == KIND_LOCK {
            locks += 1;
            lock_min = lock_min.min((*s).expire_at);
            if (*s).expire_at == 0 || (*s).val_len == 0 {
                return Some(format!("slot {i} holds a lock without a TTL or token"));
            }
        }
        if (*s).key_len as usize > kv.g.key_max || (*s).val_len as usize > kv.g.val_max {
            return Some(format!("slot {i} has a key or value length beyond the slot size"));
        }
        let fixed_size = match (*s).kind {
            KIND_BUCKET => Some(bucket::VAL_SIZE),
            KIND_ZSET => Some(std::mem::size_of::<ZsetVal>()),
            KIND_HASH | KIND_SET => Some(std::mem::size_of::<ListVal>()),
            kind if RegionKind::of_kind(kind).is_some() => Some(std::mem::size_of::<BlockRef>()),
            _ => None,
        };
        if (*s).kind == KIND_JSON && std::str::from_utf8(kv.val_of(s)).is_err() {
            return Some(format!("slot {i} holds jsonb text that is not UTF-8"));
        }
        if fixed_size.is_some_and(|n| n != (*s).val_len as usize) {
            return Some(format!("slot {i} holds a value of the wrong size for its kind"));
        }
        if (*s).expire_at != 0 {
            with_ttl += 1;
        }
        if kv.shard_of((*s).hash) != shard || kv.hash_key(kv.key_of(s)) != (*s).hash {
            return Some(format!("slot {i} holds a key hashed to another shard"));
        }
        if kv.find(shard, (*s).hash, kv.key_of(s)) != Some(i) {
            return Some(format!("slot {i} is not reachable from its home slot"));
        }
        if (*s).kind == KIND_ZSET {
            let zv: ZsetVal = kv.read_val_as(s);
            let _z = kv.zset_lock(false);
            if let Err(e) = kv.zset_check(&zv) {
                return Some(format!("sorted set in slot {i}: {e}"));
            }
            if zv.count == 0 {
                return Some(format!("sorted set in slot {i} is empty"));
            }
            acc.zset_elements += zv.count as u64;
            acc.owner(KIND_ZSET, zv.zid);
        }
        if (*s).kind == KIND_HASH {
            let hv: ListVal = kv.read_val_as(s);
            let _h = kv.hash_lock(false);
            if let Err(e) = kv.hash_check(&hv) {
                return Some(format!("hash in slot {i}: {e}"));
            }
            if hv.count == 0 {
                return Some(format!("hash in slot {i} is empty"));
            }
            acc.hash_elements += hv.count as u64;
            acc.owner(KIND_HASH, hv.owner);
        }
        if (*s).kind == KIND_SET {
            let sv: ListVal = kv.read_val_as(s);
            let _s = kv.set_lock(false);
            if let Err(e) = kv.set_check(&sv) {
                return Some(format!("set in slot {i}: {e}"));
            }
            if sv.count == 0 {
                return Some(format!("set in slot {i} is empty"));
            }
            acc.set_elements += sv.count as u64;
            acc.owner(KIND_SET, sv.owner);
        }
        if let Some(r) = RegionKind::of_kind((*s).kind) {
            let br: BlockRef = kv.read_val_as(s);
            let in_use = {
                let _r = kv.region_lock(r, false);
                kv.region(r).in_use(br.block)
            };
            if !in_use {
                return Some(format!("{} in slot {i} points to block {} that is not in use", r.name(), br.block));
            }
            if !acc.blocks.insert((r.index(), br.block)) {
                return Some(format!("{} block {} is owned by two keys", r.name(), br.block));
            }
            acc.region_keys[r.index()] += 1;
            // The shard lock guards the block's contents.
            let block = kv.region(r).block_ref(br.block);
            let check = match r {
                RegionKind::Hll => hll::check(block),
                RegionKind::Bloom => bloom::check(block),
                RegionKind::Cuckoo => cuckoo::check(block),
                RegionKind::CountMin => cms::check(block),
                RegionKind::Topk => topk::check(block),
                RegionKind::Bitmap => bitmap::check(block, bitmap_bytes()),
            };
            if let Err(e) = check {
                return Some(format!("{} in slot {i}: {e}", r.name()));
            }
        }
    }
    let sh = kv.shard(shard);
    acc.live += live as i64;
    if (*sh).count != live || (*sh).ttl_count != with_ttl || (*sh).locks != locks {
        return Some(format!(
            "count {}/{}, ttl_count {}/{} and locks {}/{} (stored/actual)",
            (*sh).count, live, (*sh).ttl_count, with_ttl, (*sh).locks, locks
        ));
    }
    if (*sh).lock_min_expire > lock_min {
        return Some(format!(
            "lock_min_expire {} is later than the earliest lock expiry {lock_min}",
            (*sh).lock_min_expire
        ));
    }
    if locks > kv.g.lock_cap_per_shard || live > kv.g.cap_per_shard {
        return Some(format!("{live} entries / {locks} locks exceed the shard's capacity"));
    }
    None
}

#[pg_schema]
mod kv {
    use super::*;

    // ---------------------------------------------------------------- strings

    /// Stores `value` under `key`, replacing any previous value (of any kind) and TTL.
    #[pg_extern]
    fn set(key: &str, value: &str, ttl: default!(Option<Interval>, "NULL")) {
        let kv = super::kv();
        let (key, val) = (key.as_bytes(), value.as_bytes());
        kv.check_sizes(key, Some(val));
        let now = now();
        let expire_at = match ttl {
            None => 0,
            Some(ttl) => now.saturating_add(interval_to_micros(&ttl)),
        };
        let hash = kv.hash_key(key);
        let shard = kv.shard_of(hash);
        let result = {
            let _g = kv.lock(shard, true);
            unsafe { kv.upsert_string(shard, hash, key, val, expire_at, now) }
        };
        result.unwrap_or_else(|e| e.raise());
        unsafe { (*kv.hdr).sets.fetch_add(1, Relaxed) };
    }

    /// Returns the value, or NULL when the key is missing or expired.
    #[pg_extern]
    fn get(key: &str) -> Option<String> {
        let kv = super::kv();
        let key = key.as_bytes();
        if key.len() > kv.g.key_max {
            return None;
        }
        let hash = kv.hash_key(key);
        let shard = kv.shard_of(hash);
        let now = now();
        let result: Result<Option<String>, KvError> = {
            let _g = kv.lock(shard, false);
            unsafe {
                match kv.find(shard, hash, key) {
                    Some(i) if !is_expired(kv.slot(shard, i), now) => {
                        let s = kv.slot(shard, i);
                        if (*s).kind != KIND_STRING && (*s).kind != KIND_LOCK {
                            Err(KvError::WrongType)
                        } else {
                            (*s).last_access.store(now, Relaxed);
                            // Values come from text arguments, but the keyspace is
                            // shared by every database of the cluster: validate.
                            String::from_utf8(kv.val_of(s).to_vec()).map(Some).map_err(|_| KvError::BadEncoding)
                        }
                    }
                    _ => Ok(None),
                }
            }
        };
        let value = result.unwrap_or_else(|e| e.raise());
        let counter = unsafe {
            if value.is_some() {
                &(*kv.hdr).hits
            } else {
                &(*kv.hdr).misses
            }
        };
        counter.fetch_add(1, Relaxed);
        value
    }

    /// Atomically adds `delta` to an integer value and returns the result.
    /// A missing or expired key starts at 0. An existing TTL is kept, as in Redis.
    #[pg_extern]
    fn incr(key: &str, delta: default!(i64, 1)) -> i64 {
        let kv = super::kv();
        let key = key.as_bytes();
        kv.check_sizes(key, None);
        let hash = kv.hash_key(key);
        let shard = kv.shard_of(hash);
        let now = now();
        let result: Result<i64, KvError> = {
            let _g = kv.lock(shard, true);
            unsafe {
                match kv.find(shard, hash, key) {
                    Some(i) if !is_expired(kv.slot(shard, i), now) => {
                        let s = kv.slot(shard, i);
                        if (*s).kind != KIND_STRING {
                            Err(KvError::WrongType)
                        } else {
                            let current = std::str::from_utf8(kv.val_of(s))
                                .ok()
                                .and_then(|v| v.parse::<i64>().ok());
                            match current.map(|c| c.checked_add(delta)) {
                                None => Err(KvError::NotInteger),
                                Some(None) => Err(KvError::Overflow),
                                Some(Some(next)) => {
                                    kv.write_val(s, next.to_string().as_bytes());
                                    (*s).last_access.store(now, Relaxed);
                                    Ok(next)
                                }
                            }
                        }
                    }
                    Some(i) => {
                        let s = kv.slot(shard, i);
                        kv.release_value(shard, s);
                        kv.write_val(s, delta.to_string().as_bytes());
                        kv.set_expiry(shard, s, 0);
                        (*s).last_access.store(now, Relaxed);
                        Ok(delta)
                    }
                    None => {
                        let val = delta.to_string();
                        kv.insert_new(shard, hash, key, val.as_bytes(), KIND_STRING, 0, now).map(|_| delta)
                    }
                }
            }
        };
        result.unwrap_or_else(|e| e.raise())
    }

    /// Redis SET NX: stores `value` only if `key` does not exist (no live key of
    /// any kind). Returns whether it was stored.
    #[pg_extern]
    fn set_nx(key: &str, value: &str, ttl: default!(Option<Interval>, "NULL")) -> bool {
        set_cond_core(key, value, ttl, SetCond::Nx, false)
    }

    /// Redis SET XX: stores `value` only if `key` exists (a live key of any kind,
    /// which is replaced by the string). Returns whether it was stored.
    #[pg_extern]
    fn set_xx(key: &str, value: &str, ttl: default!(Option<Interval>, "NULL")) -> bool {
        set_cond_core(key, value, ttl, SetCond::Xx, false)
    }

    // ------------------------------------------------------------------ locks

    /// Takes the lock `key` for `token` if no live key exists; it expires after
    /// `ttl` unless extended. Locks are never evicted, and only unlock/extend
    /// with the token can change them. Returns whether the lock was acquired.
    #[pg_extern]
    fn lock(key: &str, token: &str, ttl: Interval) -> bool {
        let kv = super::kv();
        check_token(&kv, key.as_bytes(), token);
        set_cond_core(key, token, Some(ttl), SetCond::Nx, true)
    }

    /// Releases the lock `key` if it is held by `token`. Returns whether it was
    /// released; another owner's lock is never touched.
    #[pg_extern]
    fn unlock(key: &str, token: &str) -> bool {
        let kv = super::kv();
        let key = key.as_bytes();
        if token.is_empty() {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: lock token must not be empty", None);
        }
        if key.len() > kv.g.key_max || token.len() > kv.g.val_max {
            return false;
        }
        with_key_locked(key, |kv, shard, hash, now| unsafe { kv.unlock(shard, hash, key, token.as_bytes(), now) })
    }

    /// Resets the lock's expiry to `ttl` from now if it is held by `token`.
    /// Returns whether it was extended; an expired lock cannot be extended.
    #[pg_extern]
    fn extend(key: &str, token: &str, ttl: Interval) -> bool {
        let kv = super::kv();
        let key = key.as_bytes();
        let ttl_us = interval_to_micros(&ttl);
        if token.is_empty() {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: lock token must not be empty", None);
        }
        if key.len() > kv.g.key_max || token.len() > kv.g.val_max {
            return false;
        }
        with_key_locked(key, |kv, shard, hash, now| unsafe {
            kv.extend(shard, hash, key, token.as_bytes(), now.saturating_add(ttl_us), now)
        })
    }

    /// Removes a live lock whatever its token (break-glass for a stuck owner).
    /// Owner-only, like kv.flush(). Returns whether a live lock was removed.
    #[pg_extern]
    fn force_unlock(key: &str) -> bool {
        let kv = super::kv();
        let key = key.as_bytes();
        if key.len() > kv.g.key_max {
            return false;
        }
        with_key_locked(key, |kv, shard, hash, now| unsafe { kv.force_unlock(shard, hash, key, now) })
    }

    // ------------------------------------------------------------- any kind

    /// Deletes the key. Returns true if a live entry was removed. A live lock
    /// is not deleted (55006): use kv.unlock with its token.
    #[pg_extern]
    fn del(key: &str) -> bool {
        let kv = super::kv();
        let key = key.as_bytes();
        if key.len() > kv.g.key_max {
            return false;
        }
        with_key_locked(key, |kv, shard, hash, now| unsafe {
            match kv.find(shard, hash, key) {
                Some(i) => {
                    let s = kv.slot(shard, i);
                    let live = !is_expired(s, now);
                    if live && (*s).kind == KIND_LOCK {
                        return Err(KvError::Locked);
                    }
                    kv.remove_at(shard, i);
                    Ok(live)
                }
                None => Ok(false),
            }
        })
    }

    /// Remaining time to live in milliseconds, like Redis PTTL:
    /// -1 when the key has no TTL, -2 when it does not exist.
    #[pg_extern]
    fn ttl(key: &str) -> i64 {
        let kv = super::kv();
        let key = key.as_bytes();
        if key.len() > kv.g.key_max {
            return -2;
        }
        let hash = kv.hash_key(key);
        let shard = kv.shard_of(hash);
        let now = now();
        let _g = kv.lock(shard, false);
        unsafe {
            match kv.find(shard, hash, key) {
                None => -2,
                Some(i) => {
                    let s = kv.slot(shard, i);
                    if (*s).expire_at == 0 {
                        -1
                    } else if is_expired(s, now) {
                        -2
                    } else {
                        micros_to_ms((*s).expire_at - now)
                    }
                }
            }
        }
    }

    /// Sets (or with NULL, removes) the TTL of an existing key of any kind.
    /// Returns false when the key does not exist.
    #[pg_extern]
    fn expire(key: &str, ttl: Option<Interval>) -> bool {
        let kv = super::kv();
        let key = key.as_bytes();
        if key.len() > kv.g.key_max {
            return false;
        }
        let now = now();
        let expire_at = match ttl {
            None => 0,
            Some(ttl) => now.saturating_add(interval_to_micros(&ttl)),
        };
        let hash = kv.hash_key(key);
        let shard = kv.shard_of(hash);
        let result = {
            let _g = kv.lock(shard, true);
            unsafe {
                match kv.find(shard, hash, key) {
                    Some(i) if !is_expired(kv.slot(shard, i), now) => {
                        let s = kv.slot(shard, i);
                        if (*s).kind == KIND_LOCK {
                            // Only the owner may change a lock's TTL (kv.extend), and
                            // a lock must never lose its TTL.
                            Err(KvError::Locked)
                        } else {
                            kv.set_expiry(shard, s, expire_at);
                            Ok(true)
                        }
                    }
                    _ => Ok(false),
                }
            }
        };
        result.unwrap_or_else(|e| e.raise())
    }

    // ---------------------------------------------------------- rate limiting

    /// Token bucket: allows up to `capacity` calls per `per`, refilling smoothly.
    /// Returns true and takes `cost` tokens if they are available.
    #[pg_extern]
    fn rate_limit(key: &str, capacity: i32, per: Interval, cost: default!(i32, 1)) -> bool {
        rate_limit_core(key, capacity, per, cost).allowed
    }

    /// Like rate_limit, but also reports the remaining tokens, how long to wait
    /// before retrying, and when the bucket is full again (for Retry-After and
    /// X-RateLimit-* headers).
    #[pg_extern]
    fn rate_limit_info(
        key: &str,
        capacity: i32,
        per: Interval,
        cost: default!(i32, 1),
    ) -> TableIterator<
        'static,
        (
            name!(allowed, bool),
            name!(remaining, i32),
            name!(retry_after_ms, i64),
            name!(reset_after_ms, i64),
        ),
    > {
        let r = rate_limit_core(key, capacity, per, cost);
        TableIterator::once((
            r.allowed,
            r.remaining,
            micros_to_ms(r.retry_after_us),
            micros_to_ms(r.reset_after_us),
        ))
    }

    // ------------------------------------------------------------ sorted sets

    /// Adds `member` with `score`, or updates its score. Returns true if added.
    #[pg_extern]
    fn zadd(key: &str, member: &str, score: f64) -> bool {
        if score.is_nan() {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: score must not be NaN", None);
        }
        zset_upsert(key, member, |_| score).0
    }

    /// Adds `delta` to the member's score (a missing member starts at 0) and
    /// returns the new score.
    #[pg_extern]
    fn zincrby(key: &str, member: &str, delta: f64) -> f64 {
        if delta.is_nan() {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: delta must not be NaN", None);
        }
        zset_upsert(key, member, |old| old.unwrap_or(0.0) + delta).1
    }

    #[pg_extern]
    fn zscore(key: &str, member: &str) -> Option<f64> {
        zset_read(key, |kv, zv| unsafe { kv.zset_find(zv, member.as_bytes()).map(|n| kv.zscore_of(n)) })
            .flatten()
    }

    /// 0-based rank by ascending score (ties ordered by member), or NULL.
    #[pg_extern]
    fn zrank(key: &str, member: &str) -> Option<i64> {
        zset_read(key, |kv, zv| unsafe {
            kv.zset_find(zv, member.as_bytes()).map(|n| kv.zrank_of(zv.root, n) as i64)
        })
        .flatten()
    }

    /// 0-based rank by descending score (0 = highest), or NULL.
    #[pg_extern]
    fn zrevrank(key: &str, member: &str) -> Option<i64> {
        zset_read(key, |kv, zv| unsafe {
            kv.zset_find(zv, member.as_bytes())
                .map(|n| zv.count as i64 - 1 - kv.zrank_of(zv.root, n) as i64)
        })
        .flatten()
    }

    /// Number of members (0 when the key does not exist).
    #[pg_extern]
    fn zcard(key: &str) -> i64 {
        zset_read(key, |_, zv| zv.count as i64).unwrap_or(0)
    }

    /// Members by rank, Redis ZRANGE style: `start`/`stop` are inclusive 0-based
    /// ranks, negative values count from the end; `reverse` ranks by descending score.
    #[pg_extern]
    fn zrange(
        key: &str,
        start: i64,
        stop: i64,
        reverse: default!(bool, false),
    ) -> TableIterator<'static, (name!(rank, i64), name!(member, String), name!(score, f64))> {
        let rows = zset_read(key, |kv, zv| unsafe {
            let n = zv.count as i64;
            let first = if start < 0 { start + n } else { start }.max(0);
            let last = if stop < 0 { stop + n } else { stop }.min(n - 1);
            let mut rows = Vec::new();
            for r in first..=last {
                let k = if reverse { n - 1 - r } else { r };
                let node = kv.zselect(zv.root, k as u32);
                if node == zset::NIL {
                    break;
                }
                match kv.zmember_string(node) {
                    Ok(m) => rows.push((r, m, kv.zscore_of(node))),
                    Err(e) => return Err(e),
                }
            }
            Ok(rows)
        })
        .unwrap_or(Ok(Vec::new()))
        .unwrap_or_else(|e| e.raise());
        TableIterator::new(rows)
    }

    /// Removes `member`; an emptied sorted set is deleted, as in Redis.
    #[pg_extern]
    fn zrem(key: &str, member: &str) -> bool {
        let kv = super::kv();
        let key = key.as_bytes();
        if key.len() > kv.g.key_max {
            return false;
        }
        let hash = kv.hash_key(key);
        let shard = kv.shard_of(hash);
        let now = now();
        let result: Result<bool, KvError> = {
            let _g = kv.lock(shard, true);
            unsafe {
                match kv.find(shard, hash, key) {
                    Some(i) if !is_expired(kv.slot(shard, i), now) => {
                        let s = kv.slot(shard, i);
                        if (*s).kind != KIND_ZSET {
                            Err(KvError::WrongType)
                        } else {
                            let mut zv: ZsetVal = kv.read_val_as(s);
                            let removed = {
                                let _z = kv.zset_lock(true);
                                kv.zset_remove(&mut zv, member.as_bytes())
                            };
                            kv.write_val_as(s, zv);
                            if zv.count == 0 {
                                kv.remove_at(shard, i);
                            }
                            Ok(removed)
                        }
                    }
                    _ => Ok(false),
                }
            }
        };
        result.unwrap_or_else(|e| e.raise())
    }

    // ------------------------------------------------------------------ hashes

    /// Sets `field` of the hash `key` to `value`, creating the hash if needed.
    /// Returns true if the field is new.
    #[pg_extern]
    fn hset(key: &str, field: &str, value: &str) -> bool {
        let kv = super::kv();
        kv.check_hash_field(field.as_bytes(), Some(value.as_bytes()));
        let added = list_write(key, KIND_HASH, true, hpool, |kv, hv| unsafe {
            kv.hash_set(hv, field.as_bytes(), value.as_bytes())
        })
        .unwrap_or(false);
        unsafe { (*kv.hdr).sets.fetch_add(1, Relaxed) };
        added
    }

    /// The value of `field`, or NULL when the hash or the field is missing.
    #[pg_extern]
    fn hget(key: &str, field: &str) -> Option<String> {
        list_read(key, KIND_HASH, hpool, |kv, hv| unsafe {
            kv.hash_find(hv, field.as_bytes()).map(|n| kv.hash_value_string(n)).transpose()
        })
        .flatten()
    }

    /// Removes `field`; an emptied hash is deleted, as in Redis. Returns
    /// whether the field existed.
    #[pg_extern]
    fn hdel(key: &str, field: &str) -> bool {
        list_write(key, KIND_HASH, false, hpool, |kv, hv| unsafe { Ok(kv.hash_del(hv, field.as_bytes())) })
            .unwrap_or(false)
    }

    /// All fields and values, in the order the fields were added.
    #[pg_extern]
    fn hgetall(key: &str) -> TableIterator<'static, (name!(field, String), name!(value, String))> {
        let rows = list_read(key, KIND_HASH, hpool, |kv, hv| unsafe { kv.hash_all(hv) }).unwrap_or_default();
        TableIterator::new(rows)
    }

    /// Adds `delta` to the integer value of `field` (a missing field or hash
    /// starts at 0) and returns the result. Raises 22P02 if the value is not
    /// an integer and 22003 on overflow, like kv.incr.
    #[pg_extern]
    fn hincrby(key: &str, field: &str, delta: default!(i64, 1)) -> i64 {
        let kv = super::kv();
        kv.check_hash_field(field.as_bytes(), None);
        list_write(key, KIND_HASH, true, hpool, |kv, hv| unsafe { kv.hash_incr(hv, field.as_bytes(), delta) })
            .unwrap_or(delta)
    }

    /// Number of fields (0 when the key does not exist).
    #[pg_extern]
    fn hlen(key: &str) -> i64 {
        list_read(key, KIND_HASH, hpool, |_, hv| Ok(hv.count as i64)).unwrap_or(0)
    }

    /// Whether the hash `key` has `field`.
    #[pg_extern]
    fn hexists(key: &str, field: &str) -> bool {
        list_read(key, KIND_HASH, hpool, |kv, hv| unsafe { Ok(kv.hash_find(hv, field.as_bytes()).is_some()) })
            .unwrap_or(false)
    }

    // -------------------------------------------------------------------- sets

    /// Adds `member` to the set `key`, creating the set if needed. Returns true
    /// if the member is new.
    #[pg_extern]
    fn sadd(key: &str, member: &str) -> bool {
        let kv = super::kv();
        kv.check_set_member(member.as_bytes());
        let added = list_write(key, KIND_SET, true, spool, |kv, sv| unsafe { kv.set_add(sv, member.as_bytes()) })
            .unwrap_or(false);
        unsafe { (*kv.hdr).sets.fetch_add(1, Relaxed) };
        added
    }

    /// Removes `member`; an emptied set is deleted, as in Redis. Returns
    /// whether the member was there.
    #[pg_extern]
    fn srem(key: &str, member: &str) -> bool {
        list_write(key, KIND_SET, false, spool, |kv, sv| unsafe { Ok(kv.set_remove(sv, member.as_bytes())) })
            .unwrap_or(false)
    }

    /// Whether `member` is in the set `key`.
    #[pg_extern]
    fn sismember(key: &str, member: &str) -> bool {
        list_read(key, KIND_SET, spool, |kv, sv| unsafe { Ok(kv.set_contains(sv, member.as_bytes())) })
            .unwrap_or(false)
    }

    /// All members, in the order they were added.
    #[pg_extern]
    fn smembers(key: &str) -> SetOfIterator<'static, String> {
        let rows = list_read(key, KIND_SET, spool, |kv, sv| unsafe { kv.set_members(sv) }).unwrap_or_default();
        SetOfIterator::new(rows)
    }

    /// Number of members (0 when the key does not exist).
    #[pg_extern]
    fn scard(key: &str) -> i64 {
        list_read(key, KIND_SET, spool, |_, sv| Ok(sv.count as i64)).unwrap_or(0)
    }

    // ---------------------------------------------------------- bytea, jsonb

    /// Stores binary data under `key` (any bytes, NUL included), replacing any
    /// previous value and TTL, like `kv.set`. Read it back with `kv.get_bytea`.
    #[pg_extern]
    fn set_bytea(key: &str, value: &[u8], ttl: default!(Option<Interval>, "NULL")) {
        set_value(key, value, KIND_BYTES, ttl);
    }

    /// The bytes stored by `kv.set_bytea`, unchanged, or NULL when the key is
    /// missing or expired. WRONGTYPE for keys of any other kind.
    #[pg_extern]
    fn get_bytea(key: &str) -> Option<Vec<u8>> {
        get_value(key, KIND_BYTES)
    }

    /// Internal: `kv.set_jsonb` passes its value here as text. The text is
    /// parsed as jsonb and stored in canonical form, so this cannot store
    /// invalid JSON even when called directly.
    #[pg_extern]
    fn _set_jsonb_text(key: &str, value: &str, ttl: default!(Option<Interval>, "NULL")) {
        let canonical = canonical_jsonb(value);
        set_value(key, canonical.as_bytes(), KIND_JSON, ttl);
    }

    /// Internal: the canonical jsonb text stored by `kv.set_jsonb`.
    #[pg_extern]
    fn _get_jsonb_text(key: &str) -> Option<String> {
        get_value(key, KIND_JSON)
            .map(|v| String::from_utf8(v).unwrap_or_else(|_| KvError::BadEncoding.raise()))
    }

    extension_sql!(
        r#"
-- jsonb values keep PostgreSQL's jsonb semantics: the value is stored as its
-- canonical jsonb text and parsed again on read, so key order, duplicate keys
-- and numeric precision behave exactly as for a jsonb column.
CREATE FUNCTION kv.set_jsonb(key text, value jsonb, ttl interval DEFAULT NULL) RETURNS void
  LANGUAGE sql VOLATILE PARALLEL UNSAFE
  BEGIN ATOMIC SELECT kv._set_jsonb_text(key, value::text, ttl); END;
COMMENT ON FUNCTION kv.set_jsonb(text, jsonb, interval) IS
  'Stores a jsonb value under key, replacing any previous value and TTL, like kv.set.';
CREATE FUNCTION kv.get_jsonb(key text) RETURNS jsonb
  LANGUAGE sql VOLATILE PARALLEL UNSAFE
  BEGIN ATOMIC SELECT kv._get_jsonb_text(key)::jsonb; END;
COMMENT ON FUNCTION kv.get_jsonb(text) IS
  'The jsonb value stored by kv.set_jsonb, or NULL when the key is missing or expired.';
"#,
        name = "jsonb_wrappers",
        requires = [_set_jsonb_text, _get_jsonb_text],
    );

    // ------------------------------------------------------------ HyperLogLog

    /// Adds elements to the HyperLogLog under `key`, creating it when missing.
    /// True when the estimate may have changed (a register grew or the key was
    /// created), as Redis' PFADD. Needs `pg_kv.max_hyperloglogs` > 0; 54000 when
    /// every HyperLogLog block is in use.
    #[pg_extern]
    fn pfadd(key: &str, elements: VariadicArray<'_, &str>) -> bool {
        let elements: Vec<&str> = elements.iter().map(|e| e.unwrap_or_else(|| null_argument("element"))).collect();
        let zero = |_: &mut [u8]| {};
        block_write(key, RegionKind::Hll, Some(&zero), false, |regs, created| {
            let mut changed = created;
            for e in &elements {
                changed |= hll::add(regs, e.as_bytes());
            }
            Ok(changed)
        })
        .unwrap_or(false)
    }

    /// Estimated number of distinct elements added to the HyperLogLogs under
    /// `keys` (of their union when several are given; standard error 0.81 %).
    /// Missing keys count as empty. With several keys each is read under its
    /// own lock in turn, not as one atomic snapshot.
    #[pg_extern]
    fn pfcount(keys: VariadicArray<'_, String>) -> i64 {
        let acc = hll_union(keys.iter());
        hll::estimate(&acc) as i64
    }

    /// Stores the union of `dest` and the `sources` HyperLogLogs in `dest`,
    /// creating it when missing (its TTL is kept when it exists). Sources are
    /// read one at a time under their own locks; missing ones count as empty.
    #[pg_extern]
    fn pfmerge(dest: &str, sources: VariadicArray<'_, String>) {
        let acc = hll_union(sources.iter());
        let zero = |_: &mut [u8]| {};
        block_write(dest, RegionKind::Hll, Some(&zero), false, |regs, _| {
            hll::merge_packed(&acc, regs);
            Ok(())
        });
    }

    // ---------------------------------------------------------- Bloom filters

    /// Creates an empty Bloom filter for `capacity` items at false-positive
    /// rate `error_rate` (Redis' BF.RESERVE ... NONSCALING). 42710 when the key
    /// exists; 54000 when the filter needs more than `pg_kv.bloom_filter_bytes`
    /// or every Bloom block is in use.
    #[pg_extern]
    fn bf_reserve(key: &str, error_rate: f64, capacity: i64) {
        let kv = super::kv();
        check_region_enabled(&kv, RegionKind::Bloom);
        let block = kv.region(RegionKind::Bloom).g.block_size;
        let capacity = check_bloom_params(error_rate, capacity, block);
        let init = move |b: &mut [u8]| bloom::init(b, error_rate, capacity);
        block_write(key, RegionKind::Bloom, Some(&init), true, |_, _| Ok(()));
    }

    /// Adds `item`; true if it was not in the filter yet (false may also be a
    /// false positive). A missing key gets a filter at 1 % error with the
    /// largest capacity a block holds. 54000 when the filter is at capacity.
    #[pg_extern]
    fn bf_add(key: &str, item: &str) -> bool {
        bf_add_all(key, &[item]).first().copied().unwrap_or(false)
    }

    /// `kv.bf_add` for several items, in order; one result per item. Items
    /// before one that hits the capacity stay added (54000 is raised).
    #[pg_extern]
    fn bf_madd(key: &str, items: VariadicArray<'_, &str>) -> Vec<bool> {
        let items: Vec<&str> = items.iter().map(|e| e.unwrap_or_else(|| null_argument("item"))).collect();
        bf_add_all(key, &items)
    }

    /// True if `item` may have been added (false positives at the filter's
    /// error rate, never false negatives); false for a missing key.
    #[pg_extern]
    fn bf_exists(key: &str, item: &str) -> bool {
        block_read(key, RegionKind::Bloom, |b| Ok(bloom::contains(b, item.as_bytes()))).unwrap_or(false)
    }

    /// `kv.bf_exists` for several items; one result per item.
    #[pg_extern]
    fn bf_mexists(key: &str, items: VariadicArray<'_, &str>) -> Vec<bool> {
        let items: Vec<&str> = items.iter().map(|e| e.unwrap_or_else(|| null_argument("item"))).collect();
        block_read(key, RegionKind::Bloom, |b| Ok(items.iter().map(|i| bloom::contains(b, i.as_bytes())).collect()))
            .unwrap_or_else(|| vec![false; items.len()])
    }

    /// Items added to the filter (Redis' BF.CARD); 0 for a missing key.
    #[pg_extern]
    fn bf_card(key: &str) -> i64 {
        block_read(key, RegionKind::Bloom, |b| Ok(bloom::header(b).items as i64)).unwrap_or(0)
    }

    /// The filter's parameters; no row for a missing key.
    #[pg_extern]
    fn bf_info(
        key: &str,
    ) -> TableIterator<
        'static,
        (
            name!(capacity, i64),
            name!(items, i64),
            name!(error_rate, f64),
            name!(hashes, i32),
            name!(bits, i64),
            name!(size_bytes, i64),
        ),
    > {
        let block = super::kv().region(RegionKind::Bloom).g.block_size as i64;
        let row = block_read(key, RegionKind::Bloom, |b| {
            let h = bloom::header(b);
            Ok((h.capacity as i64, h.items as i64, h.error_rate, h.hashes as i32, h.bits as i64, block))
        });
        TableIterator::new(row)
    }

    // --------------------------------------------------------- Cuckoo filters

    /// Creates an empty Cuckoo filter for `capacity` items (Redis' CF.RESERVE,
    /// non-scaling): 4-slot buckets of 16-bit fingerprints, about 0.012 %
    /// false positives when full. 42710 when the key exists; 54000 when the
    /// filter needs more than `pg_kv.cuckoo_filter_bytes` or every Cuckoo
    /// block is in use.
    #[pg_extern]
    fn cf_reserve(key: &str, capacity: i64) {
        let kv = super::kv();
        check_region_enabled(&kv, RegionKind::Cuckoo);
        let block = kv.region(RegionKind::Cuckoo).g.block_size;
        if capacity < 1 {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: capacity must be at least 1", None);
        }
        let capacity = capacity as u64;
        let needed = cuckoo::needed_bytes(capacity);
        if needed > block as u64 {
            raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "pg_kv: a Cuckoo filter for {capacity} items needs {needed} bytes; pg_kv.cuckoo_filter_bytes is {block}"
                ),
                Some(&format!(
                    "A filter holds at most {} items; raise pg_kv.cuckoo_filter_bytes (requires a restart).",
                    cuckoo::max_capacity(block)
                )),
            );
        }
        let init = move |b: &mut [u8]| cuckoo::init(b, capacity);
        block_write(key, RegionKind::Cuckoo, Some(&init), true, |_, _| Ok(()));
    }

    /// Adds `item`, also when it is there already (it is then stored twice;
    /// Redis' CF.ADD); true. A missing key gets a filter with the largest
    /// capacity a block holds. 54000, with no change, when the filter is at
    /// capacity or the item's buckets have no free slot.
    #[pg_extern]
    fn cf_add(key: &str, item: &str) -> bool {
        cf_add_one(key, item, false)
    }

    /// Adds `item` unless it (probably) is there already; true if added
    /// (Redis' CF.ADDNX).
    #[pg_extern]
    fn cf_addnx(key: &str, item: &str) -> bool {
        cf_add_one(key, item, true)
    }

    /// True if `item` may have been added (false positives possible, never
    /// false negatives for items added and not deleted); false for a missing key.
    #[pg_extern]
    fn cf_exists(key: &str, item: &str) -> bool {
        block_read(key, RegionKind::Cuckoo, |b| Ok(cuckoo::contains(b, item.as_bytes()))).unwrap_or(false)
    }

    /// Removes one copy of `item`; true if one was found. Only delete items
    /// that were added: deleting another item can remove a colliding
    /// fingerprint. False for a missing key; the filter stays when it empties.
    #[pg_extern]
    fn cf_del(key: &str, item: &str) -> bool {
        block_write(key, RegionKind::Cuckoo, None, false, |b, _| Ok(cuckoo::delete(b, item.as_bytes()))).unwrap_or(false)
    }

    /// Copies of `item`'s fingerprint in the filter (an upper bound on the
    /// times it was added and not deleted; Redis' CF.COUNT); 0 for a missing key.
    #[pg_extern]
    fn cf_count(key: &str, item: &str) -> i64 {
        block_read(key, RegionKind::Cuckoo, |b| Ok(cuckoo::count(b, item.as_bytes()) as i64)).unwrap_or(0)
    }

    /// The filter's parameters; no row for a missing key.
    #[pg_extern]
    fn cf_info(
        key: &str,
    ) -> TableIterator<
        'static,
        (
            name!(capacity, i64),
            name!(items, i64),
            name!(deletes, i64),
            name!(buckets, i64),
            name!(bucket_size, i32),
            name!(fingerprint_bits, i32),
            name!(max_iterations, i32),
            name!(size_bytes, i64),
        ),
    > {
        let block = super::kv().region(RegionKind::Cuckoo).g.block_size as i64;
        let row = block_read(key, RegionKind::Cuckoo, |b| {
            let h = cuckoo::header(b);
            Ok((
                h.capacity as i64,
                h.items as i64,
                h.deletes as i64,
                h.buckets as i64,
                h.bucket_size as i32,
                16,
                cuckoo::MAX_KICKS as i32,
                block,
            ))
        });
        TableIterator::new(row)
    }

    // ------------------------------------------------------ Count-Min sketches

    /// Creates an empty Count-Min sketch of `depth` rows of `width` 32-bit
    /// counters (Redis' CMS.INITBYDIM). 42710 when the key exists; 54000 when
    /// it needs more than `pg_kv.count_min_sketch_bytes` or every Count-Min
    /// block is in use; 22023 for a dimension below 1.
    #[pg_extern]
    fn cms_initbydim(key: &str, width: i64, depth: i64) {
        cms_create(key, width.max(0) as u64, depth.max(0) as u64);
    }

    /// Creates an empty Count-Min sketch that overestimates an item's count by
    /// at most `error` x the total count with probability `1 - probability`
    /// (Redis' CMS.INITBYPROB: width = ceil(2 / error), depth =
    /// ceil(log2(1 / probability))). 22023 unless both are in (0, 1).
    #[pg_extern]
    fn cms_initbyprob(key: &str, error: f64, probability: f64) {
        if !(error > 0.0 && error < 1.0) || !(probability > 0.0 && probability < 1.0) {
            raise(
                ERRCODE_INVALID_PARAMETER_VALUE,
                "pg_kv: error and probability must be between 0 and 1 (exclusive)",
                None,
            );
        }
        let (width, depth) = cms::dimensions(error, probability);
        cms_create(key, width, depth);
    }

    /// Adds `increment` to `item`'s count and returns its new estimate (Redis'
    /// CMS.INCRBY). 22003, with no change, when a counter would pass
    /// 4 294 967 295; 22023 for a negative increment; 42704 when the key does
    /// not exist (create the sketch first: its size is a choice).
    #[pg_extern]
    fn cms_incrby(key: &str, item: &str, increment: i64) -> i64 {
        if increment < 0 {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: increment must not be negative", None);
        }
        let Ok(by) = u32::try_from(increment) else {
            KvError::Overflow.raise()
        };
        let r = block_write(key, RegionKind::CountMin, None, false, |b, _| {
            cms::incr(b, item.as_bytes(), by).map(|e| e as i64).ok_or(KvError::Overflow)
        });
        r.unwrap_or_else(|| {
            raise(
                ERRCODE_UNDEFINED_OBJECT,
                "pg_kv: Count-Min sketch does not exist",
                Some("Create it with kv.cms_initbydim or kv.cms_initbyprob."),
            )
        })
    }

    /// `item`'s estimated count: never below the true count; 0 for a missing key.
    #[pg_extern]
    fn cms_query(key: &str, item: &str) -> i64 {
        block_read(key, RegionKind::CountMin, |b| Ok(cms::query(b, item.as_bytes()) as i64)).unwrap_or(0)
    }

    /// The sketch's dimensions and total count (Redis' CMS.INFO); no row for a
    /// missing key.
    #[pg_extern]
    fn cms_info(
        key: &str,
    ) -> TableIterator<
        'static,
        (name!(width, i32), name!(depth, i32), name!(count, i64), name!(size_bytes, i64)),
    > {
        let block = super::kv().region(RegionKind::CountMin).g.block_size as i64;
        let row = block_read(key, RegionKind::CountMin, |b| {
            let h = cms::header(b);
            Ok((h.width as i32, h.depth as i32, h.count as i64, block))
        });
        TableIterator::new(row)
    }

    // ------------------------------------------------------------------ Top-K

    /// Creates an empty Top-K keeping the `k` heaviest items (Redis'
    /// TOPK.RESERVE; HeavyKeeper with `depth` rows of `width` buckets and
    /// decay `decay`). Items may be up to `pg_kv.max_topk_item_bytes` long.
    /// 42710 when the key exists; 54000 when it needs more than
    /// `pg_kv.topk_bytes` or every Top-K block is in use; 22023 for a
    /// parameter below 1 or a decay outside (0, 1].
    #[pg_extern]
    fn topk_reserve(
        key: &str,
        k: i32,
        width: default!(i32, 8),
        depth: default!(i32, 7),
        decay: default!(f64, 0.9),
    ) {
        let kv = super::kv();
        check_region_enabled(&kv, RegionKind::Topk);
        if k < 1 || width < 1 || depth < 1 {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: k, width and depth must be at least 1", None);
        }
        if !(decay > 0.0 && decay <= 1.0) {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: decay must be in (0, 1]", None);
        }
        let block = kv.region(RegionKind::Topk).g.block_size;
        let item_bytes = MAX_TOPK_ITEM_BYTES.get() as u32;
        let (k, width, depth) = (k as u32, width as u32, depth as u32);
        let needed = topk::needed_bytes(k as u64, width as u64, depth as u64, item_bytes);
        if needed > block as u64 {
            raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "pg_kv: a Top-K of {k} items with {width} x {depth} buckets needs {needed} bytes; pg_kv.topk_bytes is {block}"
                ),
                Some("Each bucket takes 8 bytes and each of the k items 12 + pg_kv.max_topk_item_bytes (rounded up to 8); raise pg_kv.topk_bytes (requires a restart) or reduce the parameters."),
            );
        }
        let init = move |b: &mut [u8]| topk::init(b, k, width, depth, decay, item_bytes);
        block_write(key, RegionKind::Topk, Some(&init), true, |_, _| Ok(()));
    }

    /// Adds one occurrence of each item, in order (Redis' TOPK.ADD); for each,
    /// the item it expelled from the top-k, or NULL. 42704 when the key does
    /// not exist; 54000 for an item longer than the structure's item size.
    #[pg_extern]
    fn topk_add(key: &str, items: VariadicArray<'_, &str>) -> Vec<Option<String>> {
        let items: Vec<(&str, u32)> =
            items.iter().map(|e| (e.unwrap_or_else(|| null_argument("item")), 1)).collect();
        topk_add_all(key, &items)
    }

    /// Adds `increment` (1 to 100 000) occurrences of `item` (Redis'
    /// TOPK.INCRBY); the item it expelled from the top-k, or NULL.
    #[pg_extern]
    fn topk_incrby(key: &str, item: &str, increment: i64) -> Option<String> {
        if !(1..=topk::MAX_INCREMENT as i64).contains(&increment) {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: increment must be between 1 and 100000", None);
        }
        topk_add_all(key, &[(item, increment as u32)]).pop().flatten()
    }

    /// True if `item` is one of the top-k items (Redis' TOPK.QUERY); false
    /// for a missing key.
    #[pg_extern]
    fn topk_query(key: &str, item: &str) -> bool {
        block_read(key, RegionKind::Topk, |b| Ok(topk::query(b, item.as_bytes()))).unwrap_or(false)
    }

    /// The top-k items with their estimated counts, heaviest first (Redis'
    /// TOPK.LIST WITHCOUNT); no rows for a missing key.
    #[pg_extern]
    fn topk_list(key: &str) -> TableIterator<'static, (name!(item, String), name!(count, i64))> {
        let rows = block_read(key, RegionKind::Topk, |b| Ok(topk::list(b))).unwrap_or_default();
        let rows: Vec<(String, i64)> = rows
            .into_iter()
            .map(|(i, c)| (String::from_utf8(i).unwrap_or_else(|_| KvError::BadEncoding.raise()), c as i64))
            .collect();
        TableIterator::new(rows)
    }

    /// The structure's parameters (Redis' TOPK.INFO); no row for a missing key.
    #[pg_extern]
    fn topk_info(
        key: &str,
    ) -> TableIterator<
        'static,
        (
            name!(k, i32),
            name!(width, i32),
            name!(depth, i32),
            name!(decay, f64),
            name!(items, i32),
            name!(item_bytes, i32),
            name!(size_bytes, i64),
        ),
    > {
        let block = super::kv().region(RegionKind::Topk).g.block_size as i64;
        let row = block_read(key, RegionKind::Topk, |b| {
            let h = topk::header(b);
            Ok((h.k as i32, h.width as i32, h.depth as i32, h.decay, h.heap_len as i32, h.item_bytes as i32, block))
        });
        TableIterator::new(row)
    }

    // ---------------------------------------------------------------- Bitmaps

    /// Sets bit `offset` to `value` (0 or 1) and returns the old bit (Redis'
    /// SETBIT; offset 0 is the most significant bit of the first byte). A
    /// missing key gets a zeroed bitmap of `pg_kv.bitmap_bytes`. 54000 for an
    /// offset at or past `pg_kv.bitmap_bytes x 8`, or when every bitmap block
    /// is in use; 22023 for a negative offset or a value other than 0 or 1.
    #[pg_extern]
    fn setbit(key: &str, offset: i64, value: i32) -> i32 {
        let kv = super::kv();
        check_region_enabled(&kv, RegionKind::Bitmap);
        let offset = bit_offset(offset);
        if value != 0 && value != 1 {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: bit value must be 0 or 1", None);
        }
        let bytes = bitmap_bytes();
        if offset >= bitmap::capacity_bits(bytes) {
            raise(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!("pg_kv: bit offset {offset} is past the end of a bitmap ({} bits)", bitmap::capacity_bits(bytes)),
                Some("Every bitmap holds pg_kv.bitmap_bytes x 8 bits; raise pg_kv.bitmap_bytes (requires a restart)."),
            );
        }
        let init = |b: &mut [u8]| bitmap::init(b);
        block_write(key, RegionKind::Bitmap, Some(&init), false, |b, _| {
            Ok(bitmap::setbit(b, bytes, offset, value == 1) as i32)
        })
        .unwrap_or(0)
    }

    /// Bit `offset` (Redis' GETBIT); 0 for a missing key and for an offset
    /// past the end. 22023 for a negative offset.
    #[pg_extern]
    fn getbit(key: &str, offset: i64) -> i32 {
        let offset = bit_offset(offset);
        block_read(key, RegionKind::Bitmap, |b| Ok(bitmap::getbit(b, offset) as i32)).unwrap_or(0)
    }

    /// Set bits from `range_start` to `range_end` inclusive (Redis'
    /// BITCOUNT): byte positions, or bit positions with `unit` 'bit';
    /// negative ones count from the end of the bitmap's length (the bytes up
    /// to the highest one written). 0 for a missing key.
    #[pg_extern]
    fn bitcount(
        key: &str,
        range_start: default!(i64, 0),
        range_end: default!(i64, -1),
        unit: default!(&str, "'byte'"),
    ) -> i64 {
        let bits = bit_unit(unit);
        block_read(key, RegionKind::Bitmap, |b| Ok(bitmap::bitcount(b, range_start, range_end, bits) as i64))
            .unwrap_or(0)
    }

    /// Position of the first bit equal to `bit` (0 or 1) in the range (Redis'
    /// BITPOS, same range rules as `kv.bitcount`), or -1. Looking for a 0
    /// without `range_end` in a range of all ones answers the first position
    /// past it, as Redis does. A missing key answers 0 for a 0 and -1 for a 1.
    #[pg_extern]
    fn bitpos(
        key: &str,
        bit: i32,
        range_start: default!(i64, 0),
        range_end: default!(Option<i64>, "NULL"),
        unit: default!(&str, "'byte'"),
    ) -> i64 {
        if bit != 0 && bit != 1 {
            raise(ERRCODE_INVALID_PARAMETER_VALUE, "pg_kv: bit must be 0 or 1", None);
        }
        let bits = bit_unit(unit);
        block_read(key, RegionKind::Bitmap, |b| Ok(bitmap::bitpos(b, bit == 1, range_start, range_end, bits)))
            .unwrap_or(if bit == 0 { 0 } else { -1 })
    }

    // ----------------------------------------------------------- maintenance

    /// True when pg_kv was loaded through shared_preload_libraries, i.e. its
    /// shared memory exists and the other functions can work.
    #[pg_extern]
    fn preloaded() -> bool {
        unsafe { KV }.is_some()
    }

    // Runs last in CREATE EXTENSION. The cache is shared by every database and
    // role of the cluster, so the destructive and full-scan functions are kept
    // for the extension owner (grant them explicitly if needed), and installing
    // into a server that did not preload the library fails instead of leaving
    // functions that can only raise errors.
    extension_sql!(
        r#"
REVOKE EXECUTE ON FUNCTION kv.flush() FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION kv.verify() FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION kv.force_unlock(text) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION kv.stats_reset() FROM PUBLIC;

DO $$
BEGIN
  IF NOT kv.preloaded() THEN
    RAISE EXCEPTION 'pg_kv must be loaded through shared_preload_libraries'
      USING ERRCODE = 'object_not_in_prerequisite_state',
            HINT = 'Add pg_kv to shared_preload_libraries in postgresql.conf and restart PostgreSQL.';
  END IF;
END
$$;
"#,
        name = "finalize",
        finalize,
    );

    /// Removes all entries and returns how many were removed.
    #[pg_extern]
    fn flush() -> i64 {
        let kv = super::kv();
        let mut removed = 0i64;
        for shard in 0..kv.g.nshards {
            let _g = kv.lock(shard, true);
            removed += unsafe { kv.clear_shard(shard) } as i64;
        }
        removed
    }

    /// Checks the internal invariants and returns the number of live entries:
    /// counters match the slots, every live entry sits in its own shard and is
    /// reachable from its home slot, every container (sorted set) is well formed
    /// and its elements are all indexed, and every element pool's free list,
    /// index and usage count agree. With at most `VERIFY_GLOBAL_MAX_SHARDS`
    /// shards it also holds every shard lock at once and checks that the
    /// containers' element counts add up to each pool's usage and that no two
    /// containers share an id, i.e. no element is orphaned or shared.
    /// Raises `XX001` on corruption.
    #[pg_extern]
    fn verify() -> i64 {
        let kv = super::kv();
        let global = kv.g.nshards <= VERIFY_GLOBAL_MAX_SHARDS;
        let mut acc = Accounting::default();
        let mut problem: Option<String> = None;
        {
            // Ascending shard order, then pool locks: the global lock order.
            let all: Vec<_> = if global { (0..kv.g.nshards).map(|sh| kv.lock(sh, false)).collect() } else { Vec::new() };
            for shard in 0..kv.g.nshards {
                let _g = (!global).then(|| kv.lock(shard, false));
                if let Some(p) = unsafe { verify_shard(&kv, shard, &mut acc) } {
                    problem = Some(format!("shard {shard} is inconsistent: {p}"));
                    break;
                }
            }
            let pools = [
                ("sorted-set", kv.zpool, acc.zset_elements),
                ("hash", kv.hpool, acc.hash_elements),
                ("set", kv.spool, acc.set_elements),
            ];
            for (name, pool, held) in pools {
                if problem.is_some() {
                    break;
                }
                let used = {
                    let _p = kv.pool_lock(&pool, false);
                    unsafe { pool.check() }
                };
                problem = match used {
                    Err(p) => Some(format!("{name} element pool is inconsistent: {p}")),
                    Ok(used) if global && used as u64 != held => Some(format!(
                        "{name} element pool has {used} nodes in use but the containers hold {held}"
                    )),
                    Ok(_) => None,
                };
            }
            for r in RegionKind::ALL {
                if problem.is_some() {
                    break;
                }
                let used = {
                    let _r = kv.region_lock(r, false);
                    unsafe { kv.region(r).check() }
                };
                let held = acc.region_keys[r.index()];
                problem = match used {
                    Err(p) => Some(format!("{} region is inconsistent: {p}", r.name())),
                    Ok(used) if global && used as u64 != held => Some(format!(
                        "{} region has {used} blocks in use but {held} keys hold one",
                        r.name()
                    )),
                    Ok(_) => None,
                };
            }
            if problem.is_none() && global && acc.duplicate_owner {
                problem = Some("two containers of one type share an element-pool id".to_string());
            }
            drop(all);
        }
        if let Some(p) = problem {
            raise(ERRCODE_DATA_CORRUPTED, format!("pg_kv: {p}"), None);
        }
        if !global {
            notice!(
                "pg_kv: pg_kv.shards > {VERIFY_GLOBAL_MAX_SHARDS}: element-pool totals were not cross-checked against the containers"
            );
        }
        acc.live
    }

    /// The first columns of `kv.stats()` (through `stats_reset`). `kv.stats()`
    /// joins this row with `kv._stats_regions()`: pgrx returns at most 32
    /// columns from one function.
    #[pg_extern]
    fn _stats_base() -> TableIterator<
        'static,
        (
            name!(entries, i64),
            name!(capacity, i64),
            name!(hits, i64),
            name!(misses, i64),
            name!(sets, i64),
            name!(evictions, i64),
            name!(expired, i64),
            name!(zset_members, i64),
            name!(zset_capacity, i64),
            name!(shmem_bytes, i64),
            name!(locks, i64),
            name!(locks_fullest_shard, i64),
            name!(lock_capacity_per_shard, i64),
            name!(lock_rejections, i64),
            name!(hash_fields, i64),
            name!(hash_capacity, i64),
            name!(set_members, i64),
            name!(set_capacity, i64),
            name!(expired_reclaimed, i64),
            name!(sweeper_runs, i64),
            name!(memory_used, i64),
            name!(memory_total, i64),
            name!(stats_reset, Option<TimestampWithTimeZone>),
        ),
    > {
        let kv = super::kv();
        let (mut entries, mut locks, mut locks_fullest) = (0i64, 0i64, 0i64);
        for shard in 0..kv.g.nshards {
            let _g = kv.lock(shard, false);
            let sh = unsafe { &*kv.shard(shard) };
            entries += sh.count as i64;
            locks += sh.locks as i64;
            locks_fullest = locks_fullest.max(sh.locks as i64);
        }
        let zset_members = {
            let _z = kv.zset_lock(false);
            (unsafe { kv.zset_used() }) as i64
        };
        let hash_fields = {
            let _h = kv.hash_lock(false);
            (unsafe { kv.hpool.used() }) as i64
        };
        let set_members = {
            let _s = kv.set_lock(false);
            (unsafe { kv.spool.used() }) as i64
        };
        let blocks = region_used(&kv);
        let h = unsafe { &*kv.hdr };
        TableIterator::once((
            entries,
            kv.g.cap_per_shard as i64 * kv.g.nshards as i64,
            h.hits.load(Relaxed) as i64,
            h.misses.load(Relaxed) as i64,
            h.sets.load(Relaxed) as i64,
            h.evictions.load(Relaxed) as i64,
            h.expired.load(Relaxed) as i64,
            zset_members,
            kv.g.zpool.nodes as i64,
            kv.g.total as i64,
            locks,
            locks_fullest,
            kv.g.lock_cap_per_shard as i64,
            h.lock_rejections.load(Relaxed) as i64,
            hash_fields,
            kv.g.hpool.nodes as i64,
            set_members,
            kv.g.spool.nodes as i64,
            h.expired.load(Relaxed) as i64,
            h.sweeper_runs.load(Relaxed) as i64,
            memory_used(&kv, entries, zset_members, hash_fields, set_members, &blocks),
            kv.g.total as i64,
            timestamptz(h.stats_reset.load(Relaxed)),
        ))
    }

    /// The probabilistic-region columns of `kv.stats()`: blocks in use and
    /// region size, per type, in `RegionKind` order.
    #[pg_extern]
    fn _stats_regions() -> TableIterator<
        'static,
        (
            name!(hyperloglogs, i64),
            name!(hyperloglog_capacity, i64),
            name!(bloom_filters, i64),
            name!(bloom_filter_capacity, i64),
            name!(cuckoo_filters, i64),
            name!(cuckoo_filter_capacity, i64),
            name!(count_min_sketches, i64),
            name!(count_min_sketch_capacity, i64),
            name!(topks, i64),
            name!(topk_capacity, i64),
            name!(bitmaps, i64),
            name!(bitmap_capacity, i64),
        ),
    > {
        let kv = super::kv();
        let blocks = region_used(&kv);
        TableIterator::once((
            blocks[RegionKind::Hll.index()],
            kv.region(RegionKind::Hll).g.blocks as i64,
            blocks[RegionKind::Bloom.index()],
            kv.region(RegionKind::Bloom).g.blocks as i64,
            blocks[RegionKind::Cuckoo.index()],
            kv.region(RegionKind::Cuckoo).g.blocks as i64,
            blocks[RegionKind::CountMin.index()],
            kv.region(RegionKind::CountMin).g.blocks as i64,
            blocks[RegionKind::Topk.index()],
            kv.region(RegionKind::Topk).g.blocks as i64,
            blocks[RegionKind::Bitmap.index()],
            kv.region(RegionKind::Bitmap).g.blocks as i64,
        ))
    }

    extension_sql!(
        r#"
CREATE FUNCTION kv.stats() RETURNS TABLE (
  entries bigint,
  capacity bigint,
  hits bigint,
  misses bigint,
  sets bigint,
  evictions bigint,
  expired bigint,
  zset_members bigint,
  zset_capacity bigint,
  shmem_bytes bigint,
  locks bigint,
  locks_fullest_shard bigint,
  lock_capacity_per_shard bigint,
  lock_rejections bigint,
  hash_fields bigint,
  hash_capacity bigint,
  set_members bigint,
  set_capacity bigint,
  expired_reclaimed bigint,
  sweeper_runs bigint,
  memory_used bigint,
  memory_total bigint,
  stats_reset timestamptz,
  hyperloglogs bigint,
  hyperloglog_capacity bigint,
  bloom_filters bigint,
  bloom_filter_capacity bigint,
  cuckoo_filters bigint,
  cuckoo_filter_capacity bigint,
  count_min_sketches bigint,
  count_min_sketch_capacity bigint,
  topks bigint,
  topk_capacity bigint,
  bitmaps bigint,
  bitmap_capacity bigint
) LANGUAGE sql VOLATILE PARALLEL UNSAFE
  BEGIN ATOMIC SELECT * FROM kv._stats_base() b, kv._stats_regions() r; END;
COMMENT ON FUNCTION kv.stats() IS
  'Counters, gauges and capacities in one row. Columns are only ever appended, so SELECT * consumers keep working across versions. Counters (hits .. lock_rejections, expired_reclaimed, sweeper_runs) are cumulative since stats_reset; the rest are current values.';
"#,
        name = "stats_wrapper",
        requires = [_stats_base, _stats_regions],
    );

    /// One row per kind of key: how many keys, how many container elements
    /// (sorted-set members, hash fields, set members) and the bytes they hold
    /// (slots plus pool nodes). Scans every shard under its shared lock, so it
    /// costs O(pg_kv.max_entries); poll it at monitoring intervals, not per
    /// request. Every kind is always listed, with zeros when absent.
    #[pg_extern]
    fn stats_by_type() -> TableIterator<
        'static,
        (name!(kind, String), name!(keys, i64), name!(elements, i64), name!(memory_bytes, i64)),
    > {
        let kv = super::kv();
        let n = KIND_MAX as usize + 1;
        let (mut keys, mut elements) = (vec![0i64; n], vec![0i64; n]);
        for shard in 0..kv.g.nshards {
            let _g = kv.lock(shard, false);
            unsafe {
                for i in 0..kv.g.slots_per_shard {
                    let s = kv.slot(shard, i);
                    if (*s).state != LIVE || (*s).kind > KIND_MAX {
                        continue;
                    }
                    let k = (*s).kind as usize;
                    keys[k] += 1;
                    elements[k] += match (*s).kind {
                        KIND_ZSET => kv.read_val_as::<ZsetVal>(s).count as i64,
                        KIND_HASH | KIND_SET => kv.read_val_as::<ListVal>(s).count as i64,
                        _ => 0,
                    };
                }
            }
        }
        let node = |kind: u32| match kind {
            KIND_ZSET => kv.g.zpool.node_size,
            KIND_HASH => kv.g.hpool.node_size,
            KIND_SET => kv.g.spool.node_size,
            _ => 0,
        } as i64;
        // Bytes per key outside its slot: a region block.
        let block = |kind: u32| RegionKind::of_kind(kind).map_or(0, |r| kv.region(r).g.block_size as i64);
        let rows: Vec<_> = (0..=KIND_MAX)
            .map(|kind| {
                let k = kind as usize;
                (
                    kind_name(kind).to_string(),
                    keys[k],
                    elements[k],
                    keys[k] * (kv.g.slot_size as i64 + block(kind)) + elements[k] * node(kind),
                )
            })
            .collect();
        TableIterator::new(rows)
    }

    /// Resets the cumulative counters of `kv.stats()` (hits, misses, sets,
    /// evictions, expired, lock_rejections, sweeper_runs) and sets
    /// `stats_reset` to now. Gauges and capacities are not affected.
    /// Owner-only, like kv.flush().
    #[pg_extern]
    fn stats_reset() {
        let kv = super::kv();
        unsafe { (*kv.hdr).reset_counters(pg_sys::GetCurrentTimestamp()) };
    }
}

static mut PREV_SHMEM_REQUEST_HOOK: Option<unsafe extern "C-unwind" fn()> = None;
static mut PREV_SHMEM_STARTUP_HOOK: Option<unsafe extern "C-unwind" fn()> = None;

#[pg_guard]
unsafe extern "C-unwind" fn kv_shmem_request() {
    unsafe {
        if let Some(prev) = PREV_SHMEM_REQUEST_HOOK {
            pg_sys::submodules::ffi::pg_guard_ffi_boundary(|| prev());
        }
        let g = geometry();
        pg_sys::RequestAddinShmemSpace(g.total);
        pg_sys::RequestNamedLWLockTranche(SHMEM_NAME.as_ptr(), g.nlocks() as i32);
    }
}

#[pg_guard]
unsafe extern "C-unwind" fn kv_shmem_startup() {
    unsafe {
        if let Some(prev) = PREV_SHMEM_STARTUP_HOOK {
            pg_sys::submodules::ffi::pg_guard_ffi_boundary(|| prev());
        }
        let g = geometry();
        // AddinShmemInitLock, the same way pgrx's PgLwLock reaches it.
        let init_lock = &raw mut (*pg_sys::MainLWLockArray.add(21)).lock;
        pg_sys::LWLockAcquire(init_lock, pg_sys::LWLockMode::LW_EXCLUSIVE);

        let mut found = false;
        let base = pg_sys::ShmemInitStruct(SHMEM_NAME.as_ptr(), g.total, &mut found).cast::<u8>();
        let locks = pg_sys::GetNamedLWLockTranche(SHMEM_NAME.as_ptr());
        KV = Some(Kv::attach(g, base, locks, !found));

        pg_sys::LWLockRelease(init_lock);
    }
}

/// Background worker that reclaims expired entries even when nobody reads them.
#[pg_guard]
#[unsafe(no_mangle)]
pub extern "C-unwind" fn pg_kv_sweeper_main(_arg: pg_sys::Datum) {
    BackgroundWorker::attach_signal_handlers(SignalWakeFlags::SIGHUP | SignalWakeFlags::SIGTERM);
    let kv = kv();
    loop {
        let interval = Duration::from_millis(SWEEP_INTERVAL_MS.get().max(10) as u64);
        if !BackgroundWorker::wait_latch(Some(interval)) {
            break;
        }
        let now = now();
        for shard in 0..kv.g.nshards {
            // In chunks, releasing the shard lock in between, so a sweep never
            // stalls a large shard's readers and writers for a whole scan.
            let mut start = 0;
            loop {
                let next = {
                    let _g = kv.lock(shard, true);
                    unsafe { kv.purge_expired_chunk(shard, now, start, store::SWEEP_CHUNK) }
                };
                if next == 0 {
                    break;
                }
                start = next;
            }
        }
        unsafe { (*kv.hdr).sweeper_runs.fetch_add(1, Relaxed) };
    }
}

fn define_int(
    name: &'static CStr,
    short: &'static CStr,
    long: &'static CStr,
    setting: &'static GucSetting<i32>,
    min: i32,
    max: i32,
) {
    GucRegistry::define_int_guc(name, short, long, setting, min, max, GucContext::Postmaster, GucFlags::default());
}

#[pg_guard]
pub extern "C-unwind" fn _PG_init() {
    // Without preloading there is no shared memory; the SQL functions then raise
    // an error that says how to fix it.
    if unsafe { !pg_sys::process_shared_preload_libraries_in_progress } {
        return;
    }

    define_int(
        c"pg_kv.max_entries",
        c"Maximum number of keys kept in the cache.",
        c"Shared memory is sized for this many keys at server start; beyond it, keys are evicted (sampled LRU).",
        &MAX_ENTRIES,
        16,
        i32::MAX / 4,
    );
    define_int(
        c"pg_kv.max_key_bytes",
        c"Maximum key size in bytes.",
        c"Every slot reserves this many bytes for the key.",
        &MAX_KEY_BYTES,
        1,
        65535,
    );
    define_int(
        c"pg_kv.max_value_bytes",
        c"Maximum value size in bytes.",
        c"Every slot reserves this many bytes for the value.",
        &MAX_VALUE_BYTES,
        32,
        1 << 20,
    );
    define_int(
        c"pg_kv.shards",
        c"Number of independently locked shards.",
        c"More shards reduce lock contention between concurrent sessions.",
        &SHARDS,
        1,
        4096,
    );
    define_int(
        c"pg_kv.sweep_interval_ms",
        c"How often the background worker removes expired entries.",
        c"Expired entries are never returned; the sweep only reclaims their memory.",
        &SWEEP_INTERVAL_MS,
        10,
        3_600_000,
    );
    define_int(
        c"pg_kv.max_zset_members",
        c"Total sorted-set members across all sorted sets (0 disables sorted sets).",
        c"Members come from one shared node pool; zadd fails when it is full.",
        &MAX_ZSET_MEMBERS,
        0,
        i32::MAX / 4,
    );
    define_int(
        c"pg_kv.max_member_bytes",
        c"Maximum sorted-set member size in bytes.",
        c"Every pool node reserves this many bytes for the member.",
        &MAX_MEMBER_BYTES,
        1,
        65535,
    );

    define_int(
        c"pg_kv.max_hash_fields",
        c"Total hash fields across all hashes (0 disables hashes).",
        c"Fields come from one shared pool sized at server start; hset fails with 54000 when it is full.",
        &MAX_HASH_FIELDS,
        0,
        i32::MAX / 4,
    );
    define_int(
        c"pg_kv.max_hash_field_bytes",
        c"Maximum hash field name size in bytes.",
        c"Every hash pool node reserves this many bytes for the field name.",
        &MAX_HASH_FIELD_BYTES,
        1,
        65535,
    );
    define_int(
        c"pg_kv.max_hash_value_bytes",
        c"Maximum hash field value size in bytes.",
        c"Every hash pool node reserves this many bytes for the value (at least 32, so any kv.hincrby result fits).",
        &MAX_HASH_VALUE_BYTES,
        32,
        65535,
    );
    define_int(
        c"pg_kv.max_set_members",
        c"Total set members across all sets (0 disables sets).",
        c"Members come from one shared pool sized at server start; sadd fails with 54000 when it is full.",
        &MAX_SET_MEMBERS,
        0,
        i32::MAX / 4,
    );
    define_int(
        c"pg_kv.max_set_member_bytes",
        c"Maximum set member size in bytes.",
        c"Every set pool node reserves this many bytes for the member.",
        &MAX_SET_MEMBER_BYTES,
        1,
        65535,
    );
    define_int(
        c"pg_kv.max_hyperloglogs",
        c"Number of HyperLogLog structures (kv.pfadd) the server can hold (0 disables them).",
        c"Each takes a preallocated 12 KB block (precision 14, 0.81% standard error); creating one fails with 54000 when all are in use.",
        &MAX_HYPERLOGLOGS,
        0,
        1 << 20,
    );
    define_int(
        c"pg_kv.max_bloom_filters",
        c"Number of Bloom filters (kv.bf_reserve, kv.bf_add) the server can hold (0 disables them).",
        c"Each takes a preallocated block of pg_kv.bloom_filter_bytes; creating one fails with 54000 when all are in use.",
        &MAX_BLOOM_FILTERS,
        0,
        1 << 20,
    );
    define_int(
        c"pg_kv.bloom_filter_bytes",
        c"Size of every Bloom filter block in bytes, its header included.",
        c"The largest filter kv.bf_reserve can create; 16384 holds about 13 600 items at 1% error.",
        &BLOOM_FILTER_BYTES,
        64,
        1 << 26,
    );
    define_int(
        c"pg_kv.max_cuckoo_filters",
        c"Number of Cuckoo filters (kv.cf_reserve, kv.cf_add) the server can hold (0 disables them).",
        c"Each takes a preallocated block of pg_kv.cuckoo_filter_bytes; creating one fails with 54000 when all are in use.",
        &MAX_CUCKOO_FILTERS,
        0,
        1 << 20,
    );
    define_int(
        c"pg_kv.cuckoo_filter_bytes",
        c"Size of every Cuckoo filter block in bytes, its header included.",
        c"The largest filter kv.cf_reserve can create; 16384 holds 3 891 items (buckets are a power of two).",
        &CUCKOO_FILTER_BYTES,
        64,
        1 << 26,
    );
    define_int(
        c"pg_kv.max_count_min_sketches",
        c"Number of Count-Min sketches (kv.cms_initbydim, kv.cms_initbyprob) the server can hold (0 disables them).",
        c"Each takes a preallocated block of pg_kv.count_min_sketch_bytes; creating one fails with 54000 when all are in use.",
        &MAX_COUNT_MIN_SKETCHES,
        0,
        1 << 20,
    );
    define_int(
        c"pg_kv.count_min_sketch_bytes",
        c"Size of every Count-Min sketch block in bytes, its header included.",
        c"The largest sketch a block holds: (bytes - 24) / 4 counters; 65536 fits kv.cms_initbyprob(key, 0.001, 0.01) (2000 x 7).",
        &COUNT_MIN_SKETCH_BYTES,
        64,
        1 << 26,
    );
    define_int(
        c"pg_kv.max_topk",
        c"Number of Top-K structures (kv.topk_reserve) the server can hold (0 disables them).",
        c"Each takes a preallocated block of pg_kv.topk_bytes; creating one fails with 54000 when all are in use.",
        &MAX_TOPK,
        0,
        1 << 20,
    );
    define_int(
        c"pg_kv.topk_bytes",
        c"Size of every Top-K block in bytes, its header included.",
        c"A Top-K needs 40 + 8 x width x depth + k x (12 + pg_kv.max_topk_item_bytes, rounded up to 8) bytes.",
        &TOPK_BYTES,
        64,
        1 << 26,
    );
    define_int(
        c"pg_kv.max_topk_item_bytes",
        c"Largest item a Top-K stores, in bytes.",
        c"Fixed for a structure when kv.topk_reserve creates it; a longer item fails with 54000.",
        &MAX_TOPK_ITEM_BYTES,
        1,
        4096,
    );
    define_int(
        c"pg_kv.max_bitmaps",
        c"Number of bitmaps (kv.setbit) the server can hold (0 disables them).",
        c"Each takes a preallocated block of pg_kv.bitmap_bytes plus a 16-byte header; creating one fails with 54000 when all are in use.",
        &MAX_BITMAPS,
        0,
        1 << 20,
    );
    define_int(
        c"pg_kv.bitmap_bytes",
        c"Size of every bitmap in bytes: it holds pg_kv.bitmap_bytes x 8 bits.",
        c"kv.setbit at an offset at or past that fails with 54000; kv.getbit there returns 0.",
        &BITMAP_BYTES,
        1,
        1 << 26,
    );
    define_int(
        c"pg_kv.lock_shard_percent",
        c"Share of each shard's capacity that locks (kv.lock) may take, in percent.",
        c"Locks are never evicted; the rest of the shard stays evictable, so ordinary writes never fail because of locks.",
        &LOCK_SHARD_PERCENT,
        1,
        90,
    );

    unsafe {
        PREV_SHMEM_REQUEST_HOOK = pg_sys::shmem_request_hook;
        pg_sys::shmem_request_hook = Some(kv_shmem_request);
        PREV_SHMEM_STARTUP_HOOK = pg_sys::shmem_startup_hook;
        pg_sys::shmem_startup_hook = Some(kv_shmem_startup);
    }

    BackgroundWorkerBuilder::new("pg_kv sweeper")
        .set_type("pg_kv sweeper")
        .set_library("pg_kv")
        .set_function("pg_kv_sweeper_main")
        .set_restart_time(Some(Duration::from_secs(5)))
        .load();
}

#[cfg(any(test, feature = "pg_test"))]
#[pg_schema]
mod tests {
    include!("tests.rs");
}

#[cfg(test)]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}

    pub fn postgresql_conf_options() -> Vec<&'static str> {
        // Tiny limits and a sweeper that never runs during the tests, so
        // capacity and on-demand reclamation are deterministic (see tests.rs).
        vec![
            "shared_preload_libraries='pg_kv'",
            "pg_kv.max_entries=1024",
            "pg_kv.shards=4",
            "pg_kv.max_zset_members=512",
            "pg_kv.max_hash_fields=256",
            "pg_kv.max_set_members=256",
            "pg_kv.max_hyperloglogs=8",
            "pg_kv.max_bloom_filters=4",
            "pg_kv.bloom_filter_bytes=4096",
            "pg_kv.max_cuckoo_filters=4",
            "pg_kv.cuckoo_filter_bytes=4096",
            "pg_kv.max_count_min_sketches=4",
            "pg_kv.count_min_sketch_bytes=4096",
            "pg_kv.max_topk=4",
            "pg_kv.topk_bytes=8192",
            "pg_kv.max_topk_item_bytes=16",
            "pg_kv.max_bitmaps=4",
            "pg_kv.bitmap_bytes=100",
            "pg_kv.sweep_interval_ms=3600000",
        ]
    }
}
