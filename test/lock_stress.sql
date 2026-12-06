-- Locks and conditional sets mixed into the stress workload. Lock operations
-- use their own 'l:' keyspace, where they race with each other, expiry, the
-- sweeper and eviction: writes to a live lock without its token raise 55006 or
-- WRONGTYPE by design (covered in locks.sql), and an error aborts a pgbench
-- client. set_nx / set_xx join the 's:' string keyspace of stress.sql. Lock TTLs stay short so
-- the tiny server's per-shard lock quota is not reached.
--   pgbench -n -c 32 -j 8 -T 20 -f /test/stress.sql@1 -f /test/lock_stress.sql@1 postgres
\set k random(1, 2000)
\set op random(1, 6)
\if :op = 1
SELECT kv.lock('l:' || :k, 't' || :client_id, interval '30 milliseconds');
\elif :op = 2
SELECT kv.unlock('l:' || :k, 't' || :client_id);
\elif :op = 3
SELECT kv.extend('l:' || :k, 't' || :client_id, interval '40 milliseconds');
\elif :op = 4
SELECT kv.set_nx('s:' || :k, 'nx', interval '20 milliseconds');
\elif :op = 5
SELECT kv.get('l:' || :k);
\else
SELECT kv.set_xx('s:' || :k, 'xx');
\endif
