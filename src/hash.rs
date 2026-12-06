//! Hashes, Redis HASH style: a key holding field → value pairs.
//!
//! The key's slot value is a `ListVal`; fields are nodes of the hash element
//! pool (`pg_kv.max_hash_fields` nodes of `max_hash_field_bytes` +
//! `max_hash_value_bytes`), kept in insertion order (`list.rs`).
//! Everything here needs the hash pool lock.

use pgrx::PgSqlErrorCode;

use crate::list::{self, ListVal};
use crate::store::{raise, Kv, KvError, PoolKind};

impl Kv {
    pub fn check_hash_field(&self, field: &[u8], value: Option<&[u8]>) {
        let g = &self.hpool.g;
        if !self.hpool.enabled() {
            raise(
                PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                "pg_kv: hashes are disabled (pg_kv.max_hash_fields = 0)",
                Some("Set pg_kv.max_hash_fields above 0 and restart PostgreSQL."),
            );
        }
        if field.len() > g.key_max {
            raise(
                PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "pg_kv: hash field is {} bytes, the limit is {} (pg_kv.max_hash_field_bytes)",
                    field.len(),
                    g.key_max
                ),
                None,
            );
        }
        if let Some(value) = value {
            if value.len() > g.val_max {
                raise(
                    PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    format!(
                        "pg_kv: hash value is {} bytes, the limit is {} (pg_kv.max_hash_value_bytes)",
                        value.len(),
                        g.val_max
                    ),
                    None,
                );
            }
        }
    }

    /// The node of `field`, if present. Needs the hash pool lock.
    pub unsafe fn hash_find(&self, hv: &ListVal, field: &[u8]) -> Option<u32> {
        list::find(&self.hpool, hv, self.elem_hash(hv.owner, field), field)
    }

    /// Sets `field` to `value`; returns true if the field is new. Needs the
    /// exclusive hash pool lock.
    pub unsafe fn hash_set(&self, hv: &mut ListVal, field: &[u8], value: &[u8]) -> Result<bool, KvError> {
        let hash = self.elem_hash(hv.owner, field);
        match list::find(&self.hpool, hv, hash, field) {
            Some(n) => {
                self.hpool.set_val(n, value);
                Ok(false)
            }
            None => list::insert(&self.hpool, hv, hash, field, value)
                .map(|_| true)
                .ok_or(KvError::PoolFull(PoolKind::Hash)),
        }
    }

    /// Adds `delta` to the integer value of `field` (a missing field starts at 0).
    /// Needs the exclusive hash pool lock.
    pub unsafe fn hash_incr(&self, hv: &mut ListVal, field: &[u8], delta: i64) -> Result<i64, KvError> {
        let hash = self.elem_hash(hv.owner, field);
        match list::find(&self.hpool, hv, hash, field) {
            Some(n) => {
                let current =
                    std::str::from_utf8(self.hpool.val_of(n)).ok().and_then(|v| v.parse::<i64>().ok());
                match current.map(|c| c.checked_add(delta)) {
                    None => Err(KvError::NotInteger),
                    Some(None) => Err(KvError::Overflow),
                    Some(Some(next)) => {
                        self.hpool.set_val(n, next.to_string().as_bytes());
                        Ok(next)
                    }
                }
            }
            None => list::insert(&self.hpool, hv, hash, field, delta.to_string().as_bytes())
                .map(|_| delta)
                .ok_or(KvError::PoolFull(PoolKind::Hash)),
        }
    }

    /// Removes `field`; false if it was not there. Needs the exclusive lock.
    pub unsafe fn hash_del(&self, hv: &mut ListVal, field: &[u8]) -> bool {
        list::remove(&self.hpool, hv, self.elem_hash(hv.owner, field), field)
    }

    /// The value of node `n` as text (validated: the keyspace is shared by
    /// every database of the cluster).
    pub unsafe fn hash_value_string(&self, n: u32) -> Result<String, KvError> {
        String::from_utf8(self.hpool.val_of(n).to_vec()).map_err(|_| KvError::BadEncoding)
    }

    pub unsafe fn hash_field_string(&self, n: u32) -> Result<String, KvError> {
        String::from_utf8(self.hpool.key_of(n).to_vec()).map_err(|_| KvError::BadEncoding)
    }

    /// All (field, value) pairs in insertion order. Needs the hash pool lock.
    pub unsafe fn hash_all(&self, hv: &ListVal) -> Result<Vec<(String, String)>, KvError> {
        let mut rows = Vec::with_capacity(hv.count as usize);
        list::for_each(&self.hpool, hv, |n| {
            rows.push((self.hash_field_string(n)?, self.hash_value_string(n)?));
            Ok(())
        })?;
        Ok(rows)
    }

    pub unsafe fn hash_check(&self, hv: &ListVal) -> Result<(), String> {
        list::check(&self.hpool, hv, |field| self.elem_hash(hv.owner, field))
    }
}
