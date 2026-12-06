-- Concurrent HyperLogLog workload over a few shared keys, with merges across
-- shards, deletes and expiry so blocks are freed and reused under load.
-- Keys come from -D hlls=N: keep N within pg_kv.max_hyperloglogs.
--   pgbench -n -c 32 -j 8 -T 15 -D hlls=8 -f /test/hll_stress.sql postgres
\set h random(1, :hlls)
\set g random(1, :hlls)
\set e random(1, 100000)
\set op random(1, 40)
\if :op <= 24
SELECT kv.pfadd('pf:' || :h, 'e' || :e, 'f' || :e);
\elif :op <= 34
SELECT kv.pfcount('pf:' || :h, 'pf:' || :g);
\elif :op <= 37
SELECT kv.pfmerge('pf:' || :h, 'pf:' || :g);
\elif :op = 38
SELECT kv.expire('pf:' || :h, interval '30 milliseconds');
\else
SELECT kv.del('pf:' || :h);
\endif
