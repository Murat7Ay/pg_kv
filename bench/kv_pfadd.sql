\set k random(1, 100000)
SELECT kv.pfadd('bench_h', 'e' || (:k)::text);
