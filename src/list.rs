//! Unordered containers (hashes, sets) on an element pool.
//!
//! A container key's slot value is a `ListVal`; its elements are pool nodes
//! linked in a circular doubly linked list in insertion order (`head.prev` is
//! the tail), so append, delete and full iteration are O(1), O(1) and O(n).
//! Elements are found through the pool's (owner, element key) index.
//!
//! Everything here needs the container's pool lock: shared to read, exclusive
//! to write.

use std::ptr;

use crate::pool::{Pool, NIL};

/// The list fields of a pool node (after `NodeHead`).
#[repr(C)]
pub struct LNode {
    prev: u32,
    next: u32,
}

/// What a hash or set key stores in its slot's value bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ListVal {
    pub owner: u64,
    pub head: u32,
    pub count: u32,
}

impl ListVal {
    pub fn new(owner: u64) -> Self {
        ListVal { owner, head: NIL, count: 0 }
    }
}

unsafe fn ln(p: &Pool, n: u32) -> *mut LNode {
    p.extra::<LNode>(n)
}

/// The node of element `key`, if present. `hash` is the element hash for
/// (owner, key).
pub unsafe fn find(p: &Pool, lv: &ListVal, hash: u64, key: &[u8]) -> Option<u32> {
    p.find(lv.owner, hash, key).map(|(_, n)| n)
}

/// Appends a new element. The caller has checked it is not present. Returns
/// None when the pool is full. Needs the exclusive lock.
pub unsafe fn insert(p: &Pool, lv: &mut ListVal, hash: u64, key: &[u8], val: &[u8]) -> Option<u32> {
    let n = p.alloc(lv.owner, hash, key, val)?;
    p.index_insert(n);
    if lv.head == NIL {
        ptr::write(ln(p, n), LNode { prev: n, next: n });
        lv.head = n;
    } else {
        let head = lv.head;
        let tail = (*ln(p, head)).prev;
        ptr::write(ln(p, n), LNode { prev: tail, next: head });
        (*ln(p, tail)).next = n;
        (*ln(p, head)).prev = n;
    }
    lv.count += 1;
    Some(n)
}

/// Unlinks, unindexes and frees element `key`; false if it was not there.
/// Needs the exclusive lock.
pub unsafe fn remove(p: &Pool, lv: &mut ListVal, hash: u64, key: &[u8]) -> bool {
    let Some((pos, n)) = p.find(lv.owner, hash, key) else {
        return false;
    };
    let LNode { prev, next } = ptr::read(ln(p, n));
    if next == n {
        lv.head = NIL;
    } else {
        (*ln(p, prev)).next = next;
        (*ln(p, next)).prev = prev;
        if lv.head == n {
            lv.head = next;
        }
    }
    p.index_remove_at(pos);
    p.free(n);
    lv.count -= 1;
    true
}

/// Frees every element and leaves the container empty. Needs the exclusive lock.
pub unsafe fn clear(p: &Pool, lv: &mut ListVal) {
    let mut n = lv.head;
    for _ in 0..lv.count {
        if n == NIL {
            break;
        }
        let next = (*ln(p, n)).next;
        p.remove(n);
        n = next;
    }
    lv.head = NIL;
    lv.count = 0;
}

/// Calls `f` on every element node in insertion order.
pub unsafe fn for_each<E>(p: &Pool, lv: &ListVal, mut f: impl FnMut(u32) -> Result<(), E>) -> Result<(), E> {
    let mut n = lv.head;
    for _ in 0..lv.count {
        f(n)?;
        n = (*ln(p, n)).next;
    }
    Ok(())
}

/// Checks the list against the count and the index: every node is in use,
/// belongs to this container, has a consistent hash (`hash_of(key)`), is
/// reachable through the index (so keys are unique), and the links agree.
pub unsafe fn check(p: &Pool, lv: &ListVal, hash_of: impl Fn(&[u8]) -> u64) -> Result<(), String> {
    if (lv.count == 0) != (lv.head == NIL) {
        return Err(format!("count {} disagrees with the list head", lv.count));
    }
    let mut n = lv.head;
    for i in 0..lv.count {
        if n >= p.g.nodes || !p.in_use(n) {
            return Err(format!("element {i} is a free or invalid node"));
        }
        let h = p.head(n);
        if (*h).owner != lv.owner {
            return Err(format!("node {n} belongs to another container"));
        }
        if (*h).hash != hash_of(p.key_of(n)) || p.find(lv.owner, (*h).hash, p.key_of(n)).map(|(_, m)| m) != Some(n) {
            return Err(format!("node {n} is not reachable through the element index"));
        }
        let next = (*ln(p, n)).next;
        if next >= p.g.nodes || (*ln(p, next)).prev != n {
            return Err(format!("node {n} has inconsistent links"));
        }
        n = next;
    }
    if n != lv.head {
        return Err(format!("the list does not close after {} elements", lv.count));
    }
    Ok(())
}
