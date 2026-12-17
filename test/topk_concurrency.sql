-- 32 clients add items to one Top-K: h1..h5 with shares 15, 12, 9, 6 and 3 %,
-- the rest noise over 20 000 items, and record the heavy items' true counts
-- in ordinary counters. Afterwards the top 5 must be h1..h5 in order with
-- counts at most, and within 10 % of, the recorded ones: a lost update shows.
\set x random(1, 100)
\if :x <= 15
\set item 1
\elif :x <= 27
\set item 2
\elif :x <= 36
\set item 3
\elif :x <= 42
\set item 4
\elif :x <= 45
\set item 5
\else
\set item 0
\endif
\if :item > 0
SELECT kv.topk_add('tc-k', 'h' || :item);
SELECT kv.incr('tc-t-h' || :item);
\else
\set l random(1, 20000)
SELECT kv.topk_add('tc-k', 'l' || :l);
\endif
