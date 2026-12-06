-- Many sessions compete for a few locks (set up by lock_concurrency_setup.sql).
-- Tokens are per client, so no two concurrent holders share one.
--   pgbench -n -c 32 -j 8 -T 10 -f /test/lock_concurrency.sql postgres
\set k random(1, 4)
SELECT public.kv_test_lock_cycle('lc' || :k, 'client' || :client_id);
