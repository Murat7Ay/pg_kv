-- Concurrent hash workload over a few shared hashes, including whole-hash
-- deletes and expiry so field freeing runs under load. Fields per hash come
-- from -D fields=N (8 hashes: keep 8 * N within pg_kv.max_hash_fields).
--   pgbench -n -c 32 -j 8 -T 15 -D fields=2000 -f /test/hash_stress.sql postgres
\set h random(1, 4)
\set f random(1, :fields)
\set op random(1, 40)
\if :op <= 14
SELECT kv.hset('hs:' || :h, 'f' || :f, md5(:f::text));
\elif :op <= 20
SELECT kv.hincrby('hc:' || :h, 'f' || :f, 1);
\elif :op <= 26
SELECT kv.hdel('hs:' || :h, 'f' || :f);
\elif :op <= 32
SELECT kv.hget('hs:' || :h, 'f' || :f);
\elif :op <= 35
SELECT kv.hexists('hs:' || :h, 'f' || :f), kv.hlen('hs:' || :h);
\elif :op <= 37
SELECT count(*) FROM kv.hgetall('hc:' || :h);
\elif :op = 38
SELECT kv.expire('hs:' || :h, interval '30 milliseconds');
\elif :op = 39
SELECT kv.del('hc:' || :h);
\else
SELECT kv.del('hs:' || :h);
\endif
