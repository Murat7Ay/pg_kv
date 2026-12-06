-- Concurrent set workload over a few shared sets, including whole-set deletes
-- and expiry so member freeing runs under load. Members per set come from
-- -D smembers=N (4 sets: keep 4 * N within pg_kv.max_set_members).
--   pgbench -n -c 32 -j 8 -T 15 -D smembers=2000 -f /test/set_stress.sql postgres
\set s random(1, 4)
\set m random(1, :smembers)
\set op random(1, 40)
\if :op <= 16
SELECT kv.sadd('ss:' || :s, 'm' || :m);
\elif :op <= 24
SELECT kv.srem('ss:' || :s, 'm' || :m);
\elif :op <= 34
SELECT kv.sismember('ss:' || :s, 'm' || :m);
\elif :op <= 36
SELECT kv.scard('ss:' || :s);
\elif :op = 37
SELECT count(*) FROM kv.smembers('ss:' || :s);
\elif :op = 38
SELECT kv.expire('ss:' || :s, interval '30 milliseconds');
\else
SELECT kv.del('ss:' || :s);
\endif
