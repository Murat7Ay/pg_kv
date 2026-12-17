//! Cuckoo filters against a multiset: no false negatives, counts never below
//! the true count, a refused add (full, no slot, present) changes nothing,
//! deleting an added item always succeeds.

use crate::core_cuckoo as cf;
use crate::{item, Input};
use std::collections::HashMap;

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    // Small filters (one or two buckets) are where inserts run out of slots.
    let capacity = if inp.u8() & 1 == 0 { inp.range(1, 16) } else { inp.range(1, 300) };
    let need = cf::needed_bytes(capacity) as usize;
    let block_bytes = need + inp.range(0, 64) as usize;
    let max = cf::max_capacity(block_bytes);
    assert!(max >= capacity, "max_capacity({block_bytes}) = {max} < {capacity}");
    assert!(cf::needed_bytes(max) <= block_bytes as u64);
    assert!(cf::needed_bytes(max + 1) > block_bytes as u64);
    let mut block = vec![0u8; block_bytes];
    cf::init(&mut block, capacity);
    let universe = crate::universe(&mut inp);
    let mut model: HashMap<Vec<u8>, u64> = HashMap::new();
    for _ in 0..1024 {
        if inp.is_empty() {
            break;
        }
        let op = inp.u8() % 8;
        let it = item(inp.range(0, universe));
        let before = block.clone();
        let items = cf::header(&block).items;
        match op {
            0..=3 => {
                let nx = op == 3;
                match cf::add(&mut block, &it, nx) {
                    cf::Added::Added => *model.entry(it.clone()).or_default() += 1,
                    cf::Added::Present => {
                        assert!(nx, "Present from a plain add");
                        assert!(block == before, "addnx of a present item changed the filter");
                    }
                    cf::Added::Full => {
                        assert!(items >= capacity, "full at {items} of {capacity}");
                        assert!(block == before, "a refused add changed the filter");
                    }
                    cf::Added::NoSlot => assert!(block == before, "a failed insert was not undone"),
                }
                if nx && model.get(&it).copied().unwrap_or(0) > 0 {
                    assert!(cf::contains(&block, &it));
                }
            }
            4 | 5 => {
                // Only delete what was added (a cuckoo filter's contract).
                let have = model.get(&it).copied().unwrap_or(0);
                if have > 0 {
                    assert!(cf::delete(&mut block, &it), "deleting an added item failed");
                    model.insert(it.clone(), have - 1);
                    assert_eq!(cf::header(&block).deletes, cf::header(&before).deletes + 1);
                }
            }
            _ => {
                let have = model.get(&it).copied().unwrap_or(0);
                assert!(cf::count(&block, &it) >= have, "count below the true count");
                assert!(have == 0 || cf::contains(&block, &it), "false negative");
            }
        }
        let h = cf::header(&block);
        assert_eq!(h.items, model.values().sum::<u64>(), "item count");
        cf::check(&block).unwrap_or_else(|e| panic!("check: {e}"));
    }
    for (it, &n) in &model {
        assert!(cf::count(&block, it) >= n, "count below the true count");
        assert!(n == 0 || cf::contains(&block, it), "false negative");
    }
}
