-- Concurrent bitmap workload over a few shared bitmaps, with deletes and
-- expiry so blocks are freed and reused under load. Bitmaps come from
-- -D bitmaps=N: keep N within pg_kv.max_bitmaps; offsets stay below 8000
-- (pg_kv.bitmap_bytes >= 1000).
--   pgbench -n -c 32 -j 8 -T 15 -D bitmaps=4 -f /test/bitmap_stress.sql postgres
\set m random(1, :bitmaps)
\set o random(0, 7999)
\set v random(0, 1)
\set op random(1, 40)
\if :op <= 18
SELECT kv.setbit('bm-' || :m, :o, :v);
\elif :op <= 28
SELECT kv.getbit('bm-' || :m, :o);
\elif :op <= 33
SELECT kv.bitcount('bm-' || :m, :o / 8 - 500, :o / 8);
\elif :op <= 37
SELECT kv.bitpos('bm-' || :m, :v, :o / 16);
\elif :op = 38
SELECT kv.expire('bm-' || :m, interval '30 milliseconds');
\else
SELECT kv.del('bm-' || :m);
\endif
