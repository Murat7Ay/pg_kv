//! Bloom filters: no false negatives, a full filter refuses new items and
//! changes nothing, the item count matches the adds that set bits.

use crate::core_bloom as bf;
use crate::{item, Input};
use std::collections::HashSet;

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    let capacity = inp.range(1, 400);
    let error_rate = [0.5, 0.1, 0.01, 0.001, 1e-6][inp.u8() as usize % 5];
    let need = bf::needed_bytes(error_rate, capacity) as usize;
    // The block is at least what the filter needs, sometimes more.
    let block_bytes = need + inp.range(0, 64) as usize;
    let max = bf::max_capacity(error_rate, block_bytes);
    assert!(max >= capacity, "max_capacity({error_rate}, {block_bytes}) = {max} < {capacity}");
    assert!(bf::needed_bytes(error_rate, max) <= block_bytes as u64);
    assert!(bf::needed_bytes(error_rate, max + 1) > block_bytes as u64);
    let mut block = vec![0u8; block_bytes];
    bf::init(&mut block, error_rate, capacity);
    let universe = crate::universe(&mut inp);
    let mut added = HashSet::new();
    let mut new = 0u64;
    for _ in 0..512 {
        if inp.is_empty() {
            break;
        }
        let it = item(inp.range(0, universe));
        if inp.u8() % 4 == 0 {
            if added.contains(&it) {
                assert!(bf::contains(&block, &it), "false negative");
            }
            continue;
        }
        let before = block.clone();
        match bf::add(&mut block, &it) {
            bf::Added::New => {
                assert!(!added.contains(&it), "an added item reported new");
                new += 1;
                added.insert(it.clone());
            }
            bf::Added::Present => {
                assert!(block == before, "a repeat changed the filter");
                added.insert(it.clone());
            }
            bf::Added::Full => {
                assert!(!added.contains(&it), "an added item refused as full");
                assert!(new >= capacity, "full at {new} of {capacity}");
                assert!(block == before, "a refused add changed the filter");
            }
        }
        if added.contains(&it) {
            assert!(bf::contains(&block, &it), "false negative right after the add");
        }
        let h = bf::header(&block);
        assert_eq!(h.items, new);
        assert!(h.items <= h.capacity);
        bf::check(&block).unwrap_or_else(|e| panic!("check: {e}"));
    }
    for it in &added {
        assert!(bf::contains(&block, it), "false negative");
    }
}
