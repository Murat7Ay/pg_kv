-- 32 clients add random elements of 1..5000 into one HyperLogLog. Every element
-- is drawn many times over, so the result must equal a HyperLogLog built
-- sequentially from 1..5000; a lost register update would show.
\set a random(1, 5000)
\set b random(1, 5000)
SELECT kv.pfadd('hc-con', 'c' || :a, 'c' || :b);
