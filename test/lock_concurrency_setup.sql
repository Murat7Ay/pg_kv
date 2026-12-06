-- Helper for lock_concurrency.sql: one acquire / hold / release cycle. While a
-- session holds the lock it bumps a holder counter, which must read exactly 1
-- if the lock is mutually exclusive; anything else is counted as a violation.
\set ON_ERROR_STOP on
SELECT kv.del('lock-violations'), kv.del('lock-acquired');
CREATE OR REPLACE FUNCTION public.kv_test_lock_cycle(k text, token text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT kv.lock(k, token, interval '30 seconds') THEN
    RETURN;
  END IF;
  PERFORM kv.incr('lock-acquired');
  IF kv.incr(k || '-holders') <> 1 THEN PERFORM kv.incr('lock-violations'); END IF;
  -- another token must never release or extend the lock
  IF kv.unlock(k, token || '-not-mine') THEN PERFORM kv.incr('lock-violations'); END IF;
  IF kv.extend(k, token || '-not-mine', interval '1 second') THEN PERFORM kv.incr('lock-violations'); END IF;
  IF NOT kv.extend(k, token, interval '30 seconds') THEN PERFORM kv.incr('lock-violations'); END IF;
  IF kv.lock(k, token || '-other', interval '30 seconds') THEN PERFORM kv.incr('lock-violations'); END IF;
  PERFORM kv.incr(k || '-holders', -1);
  IF NOT kv.unlock(k, token) THEN PERFORM kv.incr('lock-violations'); END IF;
END $$;
