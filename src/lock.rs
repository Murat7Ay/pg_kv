//! Conditional SET (Redis `SET NX` / `SET XX`) and lock primitives.
//!
//! A lock is an entry of kind `KIND_LOCK` whose value is the owner's token and
//! which always has a TTL. Ownership rules, enforced here and in every other
//! write path:
//!
//! - `kv.lock` creates it only when no live key exists.
//! - Only `kv.unlock` / `kv.extend` with the matching token change or remove a
//!   live lock. `kv.set`, `kv.set_xx`, `kv.del` and `kv.expire` raise
//!   `55006` (object_in_use) on it; type-specific writes (`incr`, `zadd`,
//!   `rate_limit`, ...) raise WRONGTYPE. `kv.get` and `kv.ttl` can read it.
//! - Eviction never picks a lock. Expiry (on access, on insert, by the sweeper)
//!   reclaims it like any other entry, so a lock cannot outlive its TTL.
//! - Break-glass: the owner-only `kv.force_unlock(key)` and `kv.flush()`.
//!
//! Capacity: a shard holds at most `lock_cap_per_shard` lock entries
//! (`pg_kv.lock_shard_percent` of its capacity). Because that is below the
//! shard capacity, a full shard always has evictable entries, so ordinary
//! inserts never fail because of locks; `kv.lock` itself fails with `54000`
//! when the quota is reached even after purging expired entries.
//!
//! Every function here runs inside one critical section on the key's shard
//! (exclusive lock), so the existence check, the token comparison, the TTL
//! change and the deletion are atomic with respect to other writers, the
//! sweeper and eviction. Callers pass a `now` read after the lock was acquired,
//! so a long lock wait cannot make an expired entry look live.

use crate::store::{is_expired, KvError, Kv, KIND_LOCK, KIND_STRING};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SetCond {
    /// Only when no live key exists (any kind).
    Nx,
    /// Only when a live key exists (any kind except a lock; it is replaced by a
    /// string).
    Xx,
}

impl Kv {
    /// Stores `val` under `key` if `cond` holds and returns whether it did. With
    /// `lock`, the entry becomes a lock (only valid with `SetCond::Nx` and a
    /// TTL). Needs the shard's exclusive lock and must be called without the
    /// sorted-set lock.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn set_cond(
        &self,
        shard: u32,
        hash: u64,
        key: &[u8],
        val: &[u8],
        expire_at: i64,
        now: i64,
        cond: SetCond,
        lock: bool,
    ) -> Result<bool, KvError> {
        let mut found = self.find(shard, hash, key);
        if let Some(i) = found {
            let s = self.slot(shard, i);
            let live = !is_expired(s, now);
            if live == (cond == SetCond::Nx) {
                return Ok(false);
            }
            if live && (*s).kind == KIND_LOCK {
                return Err(KvError::Locked);
            }
        } else if cond == SetCond::Xx {
            return Ok(false);
        }
        if lock && (*self.shard(shard)).locks >= self.g.lock_cap_per_shard {
            // Expired locks still count until reclaimed: reclaim them now. This
            // may remove (and move) the expired entry found above, so look again.
            self.purge_expired_locks_if_due(shard, now);
            if (*self.shard(shard)).locks >= self.g.lock_cap_per_shard {
                (*self.hdr).lock_rejections.fetch_add(1, Relaxed);
                return Err(KvError::LockQuota);
            }
            found = self.find(shard, hash, key);
        }
        match found {
            Some(i) => {
                // Replace the live (XX) or expired (NX) entry in place.
                let s = self.slot(shard, i);
                self.release_value(shard, s);
                self.write_val(s, val);
                self.set_expiry(shard, s, expire_at);
                (*s).last_access.store(now, Relaxed);
                if lock {
                    self.make_lock(shard, s);
                    self.note_lock_expiry(shard, expire_at);
                }
            }
            None => {
                let kind = if lock { KIND_LOCK } else { KIND_STRING };
                self.insert_new(shard, hash, key, val, kind, expire_at, now)?;
            }
        }
        Ok(true)
    }

    /// Index of the live lock under `key` if it holds `token`. None when the key
    /// is missing, expired or held with another token; WRONGTYPE when it holds
    /// something other than a lock.
    unsafe fn owned_by(&self, shard: u32, hash: u64, key: &[u8], token: &[u8], now: i64) -> Result<Option<u32>, KvError> {
        match self.find(shard, hash, key) {
            Some(i) if !is_expired(self.slot(shard, i), now) => {
                let s = self.slot(shard, i);
                if (*s).kind != KIND_LOCK {
                    Err(KvError::WrongType)
                } else if self.val_of(s) == token {
                    Ok(Some(i))
                } else {
                    Ok(None)
                }
            }
            _ => Ok(None),
        }
    }

    /// Deletes the lock if it holds `token`. Needs the shard's exclusive lock.
    pub unsafe fn unlock(&self, shard: u32, hash: u64, key: &[u8], token: &[u8], now: i64) -> Result<bool, KvError> {
        Ok(match self.owned_by(shard, hash, key, token, now)? {
            Some(i) => {
                self.remove_at(shard, i);
                true
            }
            None => false,
        })
    }

    /// Sets the lock's expiry to `expire_at` if it holds `token`. Needs the
    /// shard's exclusive lock.
    pub unsafe fn extend(
        &self,
        shard: u32,
        hash: u64,
        key: &[u8],
        token: &[u8],
        expire_at: i64,
        now: i64,
    ) -> Result<bool, KvError> {
        Ok(match self.owned_by(shard, hash, key, token, now)? {
            Some(i) => {
                let s = self.slot(shard, i);
                self.set_expiry(shard, s, expire_at);
                self.note_lock_expiry(shard, expire_at);
                (*s).last_access.store(now, Relaxed);
                true
            }
            None => false,
        })
    }

    /// Deletes a live lock whatever its token (break-glass, owner-only in SQL).
    /// WRONGTYPE when the key holds something else. Needs the exclusive lock.
    pub unsafe fn force_unlock(&self, shard: u32, hash: u64, key: &[u8], now: i64) -> Result<bool, KvError> {
        match self.find(shard, hash, key) {
            Some(i) if !is_expired(self.slot(shard, i), now) => {
                if (*self.slot(shard, i)).kind != KIND_LOCK {
                    return Err(KvError::WrongType);
                }
                self.remove_at(shard, i);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
