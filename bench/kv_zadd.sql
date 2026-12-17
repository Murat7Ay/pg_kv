\set k random(1, 50000)
\set s random(1, 1000000)
SELECT kv.zadd('bench_z', 'm' || (:k)::text, (:s)::float8);
