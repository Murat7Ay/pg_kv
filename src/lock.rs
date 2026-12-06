//! Conditional SET (Redis `SET NX` / `SET XX`) and lock primitives.
//!
//! A lock is an ordinary string key whose value is the owner's token and which
//! always has a TTL. `kv.lock` sets it only when no live key exists, and marks
//! the slot pinned so eviction can never hand the lock to a second owner.
//! `kv.unlock` and `kv.extend` act only when the stored value equals the token.
//!
//! Every function here runs inside one critical section on the key's shard
//! (exclusive lock), so the existence check, the token comparison, the TTL
//! change and the deletion are atomic with respect to other writers, the
//! sweeper and eviction. Callers pass a `now` read after the lock was acquired,
//! so a long lock wait cannot make an expired entry look live.

use crate::store::{is_expired, KvError, Kv, FLAG_PINNED, KIND_STRING};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SetCond {
    /// Only when no live key exists (any kind).
    Nx,
    /// Only when a live key exists (any kind; it is replaced by a string).
    Xx,
}

impl Kv {
    /// Stores the string `val` under `key` if `cond` holds and returns whether it
    /// did. With `pin`, the new entry is never evicted. Needs the shard's
    /// exclusive lock and must be called without the sorted-set lock.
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
        pin: bool,
    ) -> Result<bool, KvError> {
        let idx = match self.find(shard, hash, key) {
            Some(i) => {
                let s = self.slot(shard, i);
                let live = !is_expired(s, now);
                if live == (cond == SetCond::Nx) {
                    return Ok(false);
                }
                // Replace the live (XX) or expired (NX) entry in place.
                // release_value frees a sorted set, makes the slot a string and
                // clears its flags.
                self.release_value(s);
                self.write_val(s, val);
                self.set_expiry(shard, s, expire_at);
                (*s).last_access.store(now, Relaxed);
                i
            }
            None if cond == SetCond::Xx => return Ok(false),
            None => self.insert_new(shard, hash, key, val, KIND_STRING, expire_at, now)?,
        };
        if pin {
            (*self.slot(shard, idx)).flags |= FLAG_PINNED;
        }
        Ok(true)
    }

    /// Index of the live string entry under `key` whose value is `token`.
    /// None when the key is missing, expired or holds another token; WRONGTYPE
    /// when it holds another kind.
    unsafe fn owned_by(&self, shard: u32, hash: u64, key: &[u8], token: &[u8], now: i64) -> Result<Option<u32>, KvError> {
        match self.find(shard, hash, key) {
            Some(i) if !is_expired(self.slot(shard, i), now) => {
                let s = self.slot(shard, i);
                if (*s).kind != KIND_STRING {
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

    /// Deletes the key if it holds `token`. Needs the shard's exclusive lock.
    pub unsafe fn unlock(&self, shard: u32, hash: u64, key: &[u8], token: &[u8], now: i64) -> Result<bool, KvError> {
        Ok(match self.owned_by(shard, hash, key, token, now)? {
            Some(i) => {
                self.remove_at(shard, i);
                true
            }
            None => false,
        })
    }

    /// Sets the key's expiry to `expire_at` if it holds `token`. The pinned flag
    /// is kept as it is. Needs the shard's exclusive lock.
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
                (*s).last_access.store(now, Relaxed);
                true
            }
            None => false,
        })
    }
}
