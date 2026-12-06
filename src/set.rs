//! Sets, Redis SET style: a key holding unique members.
//!
//! The key's slot value is a `ListVal`; members are nodes of the set element
//! pool (`pg_kv.max_set_members` nodes of `max_set_member_bytes`, no value
//! bytes), kept in insertion order (`list.rs`). Everything here needs the set
//! pool lock.

use pgrx::PgSqlErrorCode;

use crate::list::{self, ListVal};
use crate::store::{raise, Kv, KvError, PoolKind};

impl Kv {
    pub fn check_set_member(&self, member: &[u8]) {
        if !self.spool.enabled() {
            raise(
                PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                "pg_kv: sets are disabled (pg_kv.max_set_members = 0)",
                Some("Set pg_kv.max_set_members above 0 and restart PostgreSQL."),
            );
        }
        if member.len() > self.spool.g.key_max {
            raise(
                PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "pg_kv: set member is {} bytes, the limit is {} (pg_kv.max_set_member_bytes)",
                    member.len(),
                    self.spool.g.key_max
                ),
                None,
            );
        }
    }

    /// Adds `member`; true if it was not there yet. Needs the exclusive set
    /// pool lock.
    pub unsafe fn set_add(&self, sv: &mut ListVal, member: &[u8]) -> Result<bool, KvError> {
        let hash = self.elem_hash(sv.owner, member);
        if list::find(&self.spool, sv, hash, member).is_some() {
            return Ok(false);
        }
        list::insert(&self.spool, sv, hash, member, &[]).map(|_| true).ok_or(KvError::PoolFull(PoolKind::Set))
    }

    /// Removes `member`; false if it was not there. Needs the exclusive lock.
    pub unsafe fn set_remove(&self, sv: &mut ListVal, member: &[u8]) -> bool {
        list::remove(&self.spool, sv, self.elem_hash(sv.owner, member), member)
    }

    pub unsafe fn set_contains(&self, sv: &ListVal, member: &[u8]) -> bool {
        list::find(&self.spool, sv, self.elem_hash(sv.owner, member), member).is_some()
    }

    /// All members in insertion order (validated UTF-8). Needs the set pool lock.
    pub unsafe fn set_members(&self, sv: &ListVal) -> Result<Vec<String>, KvError> {
        let mut out = Vec::with_capacity(sv.count as usize);
        list::for_each(&self.spool, sv, |n| {
            out.push(String::from_utf8(self.spool.key_of(n).to_vec()).map_err(|_| KvError::BadEncoding)?);
            Ok(())
        })?;
        Ok(out)
    }

    pub unsafe fn set_check(&self, sv: &ListVal) -> Result<(), String> {
        list::check(&self.spool, sv, |member| self.elem_hash(sv.owner, member))
    }
}
