-- Run on the 1.0.0 server, on the 0.1.0 data directory (test/upgrade.sh).
\set ON_ERROR_STOP on
DO $$ BEGIN
  ASSERT (SELECT extversion FROM pg_extension WHERE extname = 'pg_kv') = '0.1.0', 'still 0.1.0 before the update';
  ASSERT kv.get('before-upgrade') IS NULL, 'the restart emptied the cache';
  -- The unchanged 0.1.0 functions work on the new library before the update...
  ASSERT kv.incr('pre-update') = 1;
  ASSERT public.app_get('pre-update') = '1';
  -- ...kv.stats() does not: its 0.1.0 entry point is gone.
  BEGIN
    PERFORM kv.stats();
    RAISE EXCEPTION 'kv.stats() worked before the update';
  EXCEPTION WHEN undefined_function THEN NULL;
  END;
END $$;
ALTER EXTENSION pg_kv UPDATE TO '1.0.0';
DO $$ BEGIN
  ASSERT (SELECT extversion FROM pg_extension WHERE extname = 'pg_kv') = '1.0.0';
  ASSERT (SELECT entries FROM kv.stats()) >= 1;
  ASSERT public.app_get('pre-update') = '1', 'a wrapper over an unchanged function survives';
  -- There is no way back down.
  BEGIN
    EXECUTE $q$ALTER EXTENSION pg_kv UPDATE TO '0.1.0'$q$;
    RAISE EXCEPTION 'downgraded';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
END $$;
-- Privileges: the application role keeps its access, and gets none to the
-- new owner-only functions.
SET ROLE kv_app;
DO $$ BEGIN
  PERFORM kv.set('app-key', 'v');
  ASSERT kv.hset('app-h', 'f', 'v');
  BEGIN PERFORM kv.stats_reset(); RAISE EXCEPTION 'kv.stats_reset() allowed';
  EXCEPTION WHEN insufficient_privilege THEN NULL; END;
  BEGIN PERFORM kv.force_unlock('x'); RAISE EXCEPTION 'kv.force_unlock() allowed';
  EXCEPTION WHEN insufficient_privilege THEN NULL; END;
  BEGIN PERFORM kv.flush(); RAISE EXCEPTION 'kv.flush() allowed';
  EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
RESET ROLE;
SELECT kv.del('app-key'), kv.del('app-h'), kv.del('pre-update');

\c kv_withview
DO $$ BEGIN
  BEGIN
    EXECUTE $q$ALTER EXTENSION pg_kv UPDATE TO '1.0.0'$q$;
    RAISE EXCEPTION 'updated with a view on kv.stats()';
  EXCEPTION WHEN dependent_objects_still_exist THEN NULL;
  END;
  ASSERT (SELECT extversion FROM pg_extension WHERE extname = 'pg_kv') = '0.1.0', 'a failed update changes nothing';
END $$;
DROP VIEW kv_entries;
ALTER EXTENSION pg_kv UPDATE TO '1.0.0';
CREATE VIEW kv_entries AS SELECT entries, capacity, memory_used FROM kv.stats();
DROP VIEW kv_entries;

\c kv_plain
ALTER EXTENSION pg_kv UPDATE;
DO $$ BEGIN
  ASSERT (SELECT extversion FROM pg_extension WHERE extname = 'pg_kv') = '1.0.0', 'UPDATE without TO goes to the default version';
END $$;

\c postgres
CREATE DATABASE kv_fresh;
\c kv_fresh
CREATE EXTENSION pg_kv;
DO $$ BEGIN
  ASSERT (SELECT extversion FROM pg_extension WHERE extname = 'pg_kv') = '1.0.0';
END $$;
SELECT 'upgrade_after OK' AS result;
