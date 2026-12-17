//! Top-K (HeavyKeeper) against exact counts: estimates never exceed the true
//! count, the heap is a valid top list, expulsions are consistent, a single
//! item is counted exactly.

use crate::core_topk as topk;
use crate::{item, Input};
use std::collections::HashMap;

pub fn run(data: &[u8]) {
    let mut inp = Input::new(data);
    let k = inp.range(1, 8) as u32;
    let width = inp.range(1, 16) as u32;
    let depth = inp.range(1, 4) as u32;
    let decay = [1.0, 0.9, 0.5, 0.999, 0.01][inp.u8() as usize % 5];
    let item_bytes = inp.range(1, 16) as u32;
    let need = topk::needed_bytes(k as u64, width as u64, depth as u64, item_bytes) as usize;
    let mut block = vec![0u8; need + inp.range(0, 16) as usize];
    topk::init(&mut block, k, width, depth, decay, item_bytes);
    let universe = crate::universe(&mut inp);
    let mut truth: HashMap<Vec<u8>, u64> = HashMap::new();
    for _ in 0..512 {
        if inp.is_empty() {
            break;
        }
        let mut it = item(inp.range(0, universe));
        it.truncate(item_bytes as usize);
        let by = match inp.u8() {
            // The largest increment costs a coin flip per unit and row: rare.
            0 if inp.u8() == 0 => topk::MAX_INCREMENT,
            1..=63 => inp.range(1, 1000) as u32,
            _ => 1,
        };
        let listed: Vec<Vec<u8>> = topk::list(&block).into_iter().map(|(i, _)| i).collect();
        let expelled = topk::add(&mut block, &it, by);
        *truth.entry(it.clone()).or_default() += by as u64;
        let list = topk::list(&block);
        if let Some(x) = &expelled {
            assert!(listed.contains(x), "expelled an item that was not listed");
            assert!(*x != it, "expelled the item being added");
            assert!(!list.iter().any(|(i, _)| i == x), "the expelled item is still listed");
            assert!(list.iter().any(|(i, _)| *i == it), "an expulsion without the new item");
            assert_eq!(list.len(), k as usize);
        }
        assert!(list.len() <= k as usize);
        assert!(list.windows(2).all(|w| w[0].1 > w[1].1 || (w[0].1 == w[1].1 && w[0].0 < w[1].0)), "list order");
        for (i, c) in &list {
            let t = truth.get(i).copied().unwrap_or(0);
            assert!((*c as u64) <= t, "estimate {c} above the true count {t}");
            assert!(topk::query(&block, i));
        }
        if truth.len() == 1 {
            let t = truth[&it].min(u32::MAX as u64) as u32;
            assert_eq!(list, vec![(it.clone(), t)], "a lone item is counted exactly");
        }
        topk::check(&block).unwrap_or_else(|e| panic!("check: {e}"));
    }
}
