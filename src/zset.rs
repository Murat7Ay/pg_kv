//! Sorted sets, Redis ZSET style.
//!
//! A sorted-set key lives in the main hash table like any other key; its slot
//! value is a small header (`ZsetVal`) pointing at a treap whose nodes come from
//! the sorted-set element pool (`pool.rs`). The treap keeps subtree sizes, so
//! insert, delete, rank and select-by-rank are all O(log n). Members are found
//! through the pool's (sorted set id, member) index.
//!
//! Members are ordered by (score, member bytes), the same tie-break as Redis.
//! Everything that touches nodes or the index needs the sorted-set pool lock.

use crate::pool::Pool;
use crate::store::{raise, KvError, Kv, PoolKind, Slot};
use pgrx::PgSqlErrorCode;
use std::cmp::Ordering;

pub use crate::pool::NIL;

/// The sorted-set fields of a pool node (after `NodeHead`; the member is the
/// node's key).
#[repr(C)]
pub struct ZNode {
    score: f64,
    left: u32,
    right: u32,
    size: u32,
    prio: u32,
}

/// What a sorted-set key stores in its slot's value bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZsetVal {
    pub zid: u64,
    pub root: u32,
    pub count: u32,
}

impl ZsetVal {
    pub fn new(zid: u64) -> Self {
        ZsetVal { zid, root: NIL, count: 0 }
    }
}

impl Kv {
    fn member_hash(&self, zid: u64, member: &[u8]) -> u64 {
        self.elem_hash(zid, member)
    }

    fn zp(&self) -> &Pool {
        &self.zpool
    }

    pub fn zset_enabled(&self) -> bool {
        self.zpool.enabled()
    }

    pub fn new_zid(&self) -> u64 {
        self.zpool.new_owner()
    }

    pub fn check_member(&self, member: &[u8]) {
        if !self.zset_enabled() {
            raise(
                PgSqlErrorCode::ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE,
                "pg_kv: sorted sets are disabled (pg_kv.max_zset_members = 0)",
                Some("Set pg_kv.max_zset_members above 0 and restart PostgreSQL."),
            );
        }
        if member.len() > self.zpool.g.key_max {
            raise(
                PgSqlErrorCode::ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "pg_kv: member is {} bytes, the limit is {} (pg_kv.max_member_bytes)",
                    member.len(),
                    self.zpool.g.key_max
                ),
                None,
            );
        }
    }

    /// Nodes in use. Needs the sorted-set lock.
    pub unsafe fn zset_used(&self) -> u32 {
        self.zp().used()
    }

    unsafe fn node(&self, n: u32) -> *mut ZNode {
        self.zp().extra::<ZNode>(n)
    }

    unsafe fn member_of<'a>(&self, n: u32) -> &'a [u8] {
        self.zp().key_of(n)
    }

    /// The member as text. Members come from text arguments, but the keyspace is
    /// shared by every database of the cluster, so the bytes are validated.
    pub unsafe fn zmember_string(&self, n: u32) -> Result<String, KvError> {
        String::from_utf8(self.member_of(n).to_vec()).map_err(|_| KvError::BadEncoding)
    }

    pub unsafe fn zscore_of(&self, n: u32) -> f64 {
        (*self.node(n)).score
    }

    unsafe fn znode_alloc(&self, zid: u64, hash: u64, member: &[u8], score: f64) -> Option<u32> {
        let p = self.zp();
        let n = p.alloc(zid, hash, member, &[])?;
        let prio = (p.rand() >> 32) as u32;
        std::ptr::write(self.node(n), ZNode { score, left: NIL, right: NIL, size: 1, prio });
        Some(n)
    }

    // ---- treap with subtree sizes ----

    unsafe fn zsize(&self, t: u32) -> u32 {
        if t == NIL {
            0
        } else {
            (*self.node(t)).size
        }
    }

    unsafe fn zfix(&self, t: u32) {
        let nd = self.node(t);
        (*nd).size = 1 + self.zsize((*nd).left) + self.zsize((*nd).right);
    }

    /// Orders node `t` relative to the key (score, member).
    unsafe fn zcmp(&self, t: u32, score: f64, member: &[u8]) -> Ordering {
        (*self.node(t))
            .score
            .partial_cmp(&score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| self.member_of(t).cmp(member))
    }

    /// Splits `t` into (nodes before the key, the rest). With `inclusive`, a node
    /// equal to the key goes to the left part.
    unsafe fn zsplit(&self, t: u32, score: f64, member: &[u8], inclusive: bool) -> (u32, u32) {
        if t == NIL {
            return (NIL, NIL);
        }
        let nd = self.node(t);
        let c = self.zcmp(t, score, member);
        if c == Ordering::Less || (inclusive && c == Ordering::Equal) {
            let (l, r) = self.zsplit((*nd).right, score, member, inclusive);
            (*nd).right = l;
            self.zfix(t);
            (t, r)
        } else {
            let (l, r) = self.zsplit((*nd).left, score, member, inclusive);
            (*nd).left = r;
            self.zfix(t);
            (l, t)
        }
    }

    /// Joins two treaps where every key of `a` sorts before every key of `b`.
    unsafe fn zmerge(&self, a: u32, b: u32) -> u32 {
        if a == NIL {
            return b;
        }
        if b == NIL {
            return a;
        }
        if (*self.node(a)).prio > (*self.node(b)).prio {
            let r = self.zmerge((*self.node(a)).right, b);
            (*self.node(a)).right = r;
            self.zfix(a);
            a
        } else {
            let l = self.zmerge(a, (*self.node(b)).left);
            (*self.node(b)).left = l;
            self.zfix(b);
            b
        }
    }

    /// Inserts the detached single node `n`.
    unsafe fn ztree_insert(&self, root: u32, n: u32) -> u32 {
        let (score, member) = ((*self.node(n)).score, self.member_of(n));
        let (l, r) = self.zsplit(root, score, member, false);
        self.zmerge(self.zmerge(l, n), r)
    }

    /// Detaches the node equal to (score, member); returns (new root, node or NIL).
    unsafe fn ztree_remove(&self, root: u32, score: f64, member: &[u8]) -> (u32, u32) {
        let (l, r) = self.zsplit(root, score, member, false);
        let (mid, r) = self.zsplit(r, score, member, true);
        (self.zmerge(l, r), mid)
    }

    /// 0-based ascending rank of node `n`, which must be in the tree at `root`.
    pub unsafe fn zrank_of(&self, root: u32, n: u32) -> u32 {
        let (score, member) = ((*self.node(n)).score, self.member_of(n));
        let mut t = root;
        let mut rank = 0;
        while t != NIL {
            let nd = self.node(t);
            match self.zcmp(t, score, member) {
                Ordering::Greater => t = (*nd).left,
                Ordering::Less => {
                    rank += self.zsize((*nd).left) + 1;
                    t = (*nd).right;
                }
                Ordering::Equal => return rank + self.zsize((*nd).left),
            }
        }
        rank
    }

    /// The node with 0-based ascending rank `k`, or NIL.
    pub unsafe fn zselect(&self, root: u32, mut k: u32) -> u32 {
        let mut t = root;
        while t != NIL {
            let nd = self.node(t);
            let ls = self.zsize((*nd).left);
            if k < ls {
                t = (*nd).left;
            } else if k == ls {
                return t;
            } else {
                k -= ls + 1;
                t = (*nd).right;
            }
        }
        NIL
    }

    // ---- sorted-set operations (sorted-set lock held) ----

    pub unsafe fn zset_find(&self, zv: &ZsetVal, member: &[u8]) -> Option<u32> {
        self.zp().find(zv.zid, self.member_hash(zv.zid, member), member).map(|(_, n)| n)
    }

    /// Adds `member` with score `f(None)`, or changes its score to `f(Some(old))`.
    /// Returns (whether it was added, the new score). Needs the exclusive lock.
    pub unsafe fn zset_upsert(
        &self,
        zv: &mut ZsetVal,
        member: &[u8],
        f: impl FnOnce(Option<f64>) -> f64,
    ) -> Result<(bool, f64), KvError> {
        let hash = self.member_hash(zv.zid, member);
        match self.zp().find(zv.zid, hash, member) {
            Some((_, n)) => {
                let old = (*self.node(n)).score;
                let new = f(Some(old));
                if new.is_nan() {
                    return Err(KvError::NotANumber);
                }
                if new != old {
                    let (root, detached) = self.ztree_remove(zv.root, old, member);
                    debug_assert_eq!(detached, n);
                    let nd = self.node(n);
                    (*nd).score = new;
                    (*nd).left = NIL;
                    (*nd).right = NIL;
                    (*nd).size = 1;
                    zv.root = self.ztree_insert(root, n);
                }
                Ok((false, new))
            }
            None => {
                let new = f(None);
                if new.is_nan() {
                    return Err(KvError::NotANumber);
                }
                let n = self.znode_alloc(zv.zid, hash, member, new).ok_or(KvError::PoolFull(PoolKind::Zset))?;
                self.zp().index_insert(n);
                zv.root = self.ztree_insert(zv.root, n);
                zv.count += 1;
                Ok((true, new))
            }
        }
    }

    /// Removes `member`; returns false if it was not there. Needs the exclusive lock.
    pub unsafe fn zset_remove(&self, zv: &mut ZsetVal, member: &[u8]) -> bool {
        let hash = self.member_hash(zv.zid, member);
        let Some((pos, n)) = self.zp().find(zv.zid, hash, member) else {
            return false;
        };
        let (root, _) = self.ztree_remove(zv.root, (*self.node(n)).score, member);
        zv.root = root;
        zv.count -= 1;
        self.zp().index_remove_at(pos);
        self.zp().free(n);
        true
    }

    /// Frees every node of the sorted set stored in slot `s` and leaves it empty.
    /// Needs the exclusive sorted-set lock.
    pub(crate) unsafe fn zset_free_locked(&self, s: *mut Slot) {
        let zv: ZsetVal = self.read_val_as(s);
        let mut stack = Vec::new();
        if zv.root != NIL {
            stack.push(zv.root);
        }
        while let Some(n) = stack.pop() {
            let nd = self.node(n);
            if (*nd).left != NIL {
                stack.push((*nd).left);
            }
            if (*nd).right != NIL {
                stack.push((*nd).right);
            }
            self.zp().remove(n);
        }
        self.write_val_as(s, ZsetVal::new(zv.zid));
    }

    // ---- consistency checks for kv.verify() (sorted-set lock held) ----

    /// Checks order, subtree sizes, heap priorities and index reachability.
    pub unsafe fn zset_check(&self, zv: &ZsetVal) -> Result<(), String> {
        let mut stack = Vec::new();
        let mut t = zv.root;
        let mut prev = NIL;
        let mut visited = 0u32;
        while t != NIL || !stack.is_empty() {
            while t != NIL {
                stack.push(t);
                t = (*self.node(t)).left;
            }
            let Some(n) = stack.pop() else { break };
            let nd = self.node(n);
            let head = self.zp().head(n);
            visited += 1;
            if visited > zv.count {
                return Err(format!("tree has more nodes than its count {}", zv.count));
            }
            if !self.zp().in_use(n) || (*head).owner != zv.zid {
                return Err(format!("node {n} does not belong to this sorted set"));
            }
            if (*nd).size != 1 + self.zsize((*nd).left) + self.zsize((*nd).right) {
                return Err(format!("node {n} has a wrong subtree size"));
            }
            for child in [(*nd).left, (*nd).right] {
                if child != NIL && (*self.node(child)).prio > (*nd).prio {
                    return Err(format!("node {n} violates the heap order"));
                }
            }
            if prev != NIL && self.zcmp(prev, (*nd).score, self.member_of(n)) != Ordering::Less {
                return Err(format!("node {n} is out of order"));
            }
            if (*head).hash != self.member_hash(zv.zid, self.member_of(n))
                || self.zp().find(zv.zid, (*head).hash, self.member_of(n)).map(|(_, m)| m) != Some(n)
            {
                return Err(format!("node {n} is not reachable through the member index"));
            }
            prev = n;
            t = (*nd).right;
        }
        if visited != zv.count || self.zsize(zv.root) != zv.count {
            return Err(format!("count {} but {} nodes in the tree", zv.count, visited));
        }
        Ok(())
    }
}
