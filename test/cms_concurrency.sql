-- 32 clients increment random items of 1..100 of one Count-Min sketch by
-- random amounts, and record the same increments in ordinary counters. The
-- sketch's total must equal the recorded total and every estimate must be
-- at least the recorded count (with these dimensions the 100 items do not
-- collide in every row, so estimates are exact): a lost counter update shows.
\set a random(1, 100)
\set n random(1, 5)
SELECT kv.cms_incrby('mc-s', 'c' || :a, :n);
SELECT kv.incr('mc-t-' || :a, :n);
SELECT kv.incr('mc-total', :n);
