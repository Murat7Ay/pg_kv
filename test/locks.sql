-- Conditional SET (set_nx / set_xx) and lock primitives. Run after smoke.sql
-- (which installs the extension).
\set ON_ERROR_STOP on
\pset footer off

-- set_nx / set_xx on strings
DO $$
BEGIN
  PERFORM kv.del('nx');
  PERFORM kv.del('xx');
  ASSERT kv.set_nx('nx', '1'), 'set_nx on a missing key stores';
  ASSERT NOT kv.set_nx('nx', '2'), 'set_nx on an existing key does nothing';
  ASSERT kv.get('nx') = '1', 'set_nx kept the first value';
  ASSERT kv.ttl('nx') = -1, 'set_nx without ttl';
  ASSERT kv.set_xx('nx', '3', interval '1 hour'), 'set_xx on an existing key stores';
  ASSERT kv.get('nx') = '3' AND kv.ttl('nx') > 3500000, 'set_xx replaces value and ttl';
  ASSERT kv.set_xx('nx', '4') AND kv.ttl('nx') = -1, 'set_xx without ttl clears the ttl';
  ASSERT NOT kv.set_xx('xx', '1'), 'set_xx on a missing key does nothing';
  ASSERT kv.get('xx') IS NULL, 'set_xx did not create the key';
  ASSERT kv.set_nx('nxttl', 'v', interval '1 hour') AND kv.ttl('nxttl') > 3500000, 'set_nx with ttl';
  PERFORM kv.del('nxttl');
  ASSERT kv.set_nx('nxempty', '') AND kv.get('nxempty') = '', 'empty value';
  PERFORM kv.del('nxempty');
END $$;

-- other kinds count as existing keys; set_xx replaces them by a string
DO $$
DECLARE
  members0 bigint;
BEGIN
  PERFORM kv.del('nxz');
  PERFORM kv.zadd('nxz', 'a', 1);
  PERFORM kv.zadd('nxz', 'b', 2);
  ASSERT NOT kv.set_nx('nxz', 'v'), 'set_nx on a sorted set does nothing';
  ASSERT kv.zcard('nxz') = 2, 'the sorted set is untouched';
  SELECT zset_members INTO members0 FROM kv.stats();
  ASSERT kv.set_xx('nxz', 'v'), 'set_xx replaces a sorted set';
  ASSERT kv.get('nxz') = 'v', 'now a string';
  ASSERT (SELECT zset_members FROM kv.stats()) = members0 - 2, 'set_xx freed the members';
  PERFORM kv.rate_limit('nxb', 10, interval '1 minute');
  ASSERT NOT kv.set_nx('nxb', 'v'), 'set_nx on a token bucket does nothing';
  ASSERT kv.set_xx('nxb', 'v') AND kv.get('nxb') = 'v', 'set_xx replaces a token bucket';
  PERFORM kv.del('nxz');
  PERFORM kv.del('nxb');
END $$;

-- expired keys count as missing
DO $$
BEGIN
  PERFORM kv.set('nxe', 'old', interval '50 milliseconds');
  PERFORM kv.set('xxe', 'old', interval '50 milliseconds');
END $$;
SELECT pg_sleep(0.1);
DO $$
BEGIN
  ASSERT NOT kv.set_xx('xxe', 'x'), 'set_xx on an expired key does nothing';
  ASSERT kv.get('xxe') IS NULL, 'expired key stays gone';
  ASSERT kv.set_nx('nxe', 'new'), 'set_nx on an expired key stores';
  ASSERT kv.get('nxe') = 'new' AND kv.ttl('nxe') = -1, 'expired value and ttl replaced';
  PERFORM kv.del('nxe');
END $$;

-- lock / unlock / extend
DO $$
BEGIN
  PERFORM kv.del('lk');
  ASSERT kv.lock('lk', 'a', interval '1 hour'), 'acquire';
  ASSERT NOT kv.lock('lk', 'b', interval '1 hour'), 'a second owner is refused';
  ASSERT NOT kv.lock('lk', 'a', interval '1 hour'), 'locks are not reentrant';
  ASSERT kv.get('lk') = 'a', 'the token is the value';
  ASSERT kv.ttl('lk') BETWEEN 3599000 AND 3600000, 'lock ttl';
  ASSERT NOT kv.unlock('lk', 'b'), 'a wrong token cannot unlock';
  ASSERT kv.get('lk') = 'a', 'still held after a wrong-token unlock';
  ASSERT NOT kv.extend('lk', 'b', interval '2 hours'), 'a wrong token cannot extend';
  ASSERT kv.ttl('lk') <= 3600000, 'ttl unchanged after a wrong-token extend';
  ASSERT kv.extend('lk', 'a', interval '2 hours') AND kv.ttl('lk') > 3600000, 'the owner extends';
  ASSERT kv.extend('lk', 'a', interval '1 second') AND kv.ttl('lk') <= 1000, 'extend can shorten';
  ASSERT kv.unlock('lk', 'a'), 'the owner unlocks';
  ASSERT NOT kv.unlock('lk', 'a'), 'a second unlock returns false';
  ASSERT kv.get('lk') IS NULL, 'unlocked key is gone';
  ASSERT NOT kv.extend('lk', 'a', interval '1 second'), 'extend on a missing lock';
  ASSERT kv.lock('lk', 'b', interval '1 hour'), 'reacquire after unlock';
  ASSERT kv.unlock('lk', 'b');
END $$;

-- expiry: an expired lock is free, and its stale owner can neither extend nor
-- release the new owner's lock
DO $$ BEGIN ASSERT kv.lock('lke', 'a', interval '100 milliseconds'); END $$;
SELECT pg_sleep(0.15);
DO $$
BEGIN
  ASSERT NOT kv.extend('lke', 'a', interval '1 hour'), 'an expired lock cannot be extended';
  ASSERT NOT kv.unlock('lke', 'a'), 'an expired lock cannot be unlocked';
  ASSERT kv.lock('lke', 'b', interval '1 hour'), 'an expired lock can be taken by another owner';
  ASSERT NOT kv.unlock('lke', 'a'), 'the stale owner cannot release the new lock';
  ASSERT NOT kv.extend('lke', 'a', interval '1 hour'), 'the stale owner cannot extend the new lock';
  ASSERT kv.get('lke') = 'b', 'the new owner holds it';
  ASSERT kv.unlock('lke', 'b');
END $$;

-- only the token holder can change a live lock: every other write path refuses
-- (55006 for generic writes, WRONGTYPE for type-specific ones)
DO $$
DECLARE
  stmt text;
BEGIN
  ASSERT kv.lock('lks', 'a', interval '1 hour');
  FOREACH stmt IN ARRAY ARRAY[
    $s$kv.set('lks', 'other')$s$,
    $s$kv.set('lks', 'other', interval '1 second')$s$,
    $s$kv.set_xx('lks', 'other')$s$,
    $s$kv.del('lks')$s$,
    $s$kv.expire('lks', interval '1 second')$s$,
    $s$kv.expire('lks', NULL)$s$]
  LOOP
    BEGIN
      EXECUTE 'SELECT ' || stmt;
      RAISE EXCEPTION 'accepted on a live lock: %', stmt;
    EXCEPTION WHEN object_in_use THEN
      IF SQLERRM NOT LIKE '%holds a lock%' THEN RAISE; END IF;
    END;
  END LOOP;
  FOREACH stmt IN ARRAY ARRAY[
    $s$kv.incr('lks')$s$,
    $s$kv.zadd('lks', 'm', 1)$s$,
    $s$kv.rate_limit('lks', 5, interval '1 minute')$s$]
  LOOP
    BEGIN
      EXECUTE 'SELECT ' || stmt;
      RAISE EXCEPTION 'accepted on a live lock: %', stmt;
    EXCEPTION WHEN wrong_object_type THEN NULL;
    END;
  END LOOP;
  ASSERT NOT kv.set_nx('lks', 'other'), 'set_nx sees the lock as existing';
  ASSERT kv.get('lks') = 'a' AND kv.ttl('lks') > 3500000, 'the lock is unchanged';
  ASSERT kv.unlock('lks', 'a');

  -- a plain string is not a lock, even if it holds the token
  ASSERT kv.set_nx('lkn', 'tok', interval '1 hour');
  BEGIN
    PERFORM kv.unlock('lkn', 'tok');
    RAISE EXCEPTION 'unlock on a string accepted';
  EXCEPTION WHEN wrong_object_type THEN NULL;
  END;
  ASSERT kv.del('lkn');
END $$;

-- an expired lock is just a missing key for every write path
DO $$
BEGIN
  ASSERT kv.lock('lkx1', 'a', interval '50 milliseconds');
  ASSERT kv.lock('lkx2', 'a', interval '50 milliseconds');
  ASSERT kv.lock('lkx3', 'a', interval '50 milliseconds');
END $$;
SELECT pg_sleep(0.1);
DO $$
BEGIN
  PERFORM kv.set('lkx1', 'v');
  ASSERT kv.get('lkx1') = 'v', 'kv.set replaces an expired lock';
  ASSERT NOT kv.del('lkx2'), 'kv.del of an expired lock reports missing';
  ASSERT kv.incr('lkx3') = 1, 'incr on an expired lock starts at 0';
  PERFORM kv.del('lkx1');
  PERFORM kv.del('lkx3');
END $$;

-- break-glass: kv.force_unlock removes any live lock, owner-only
DO $$
BEGIN
  ASSERT kv.lock('lkf', 'a', interval '1 hour');
  ASSERT kv.force_unlock('lkf'), 'force_unlock removes the lock';
  ASSERT NOT kv.force_unlock('lkf'), 'nothing left to remove';
  ASSERT kv.get('lkf') IS NULL;
  PERFORM kv.set('lkf', 'v');
  BEGIN
    PERFORM kv.force_unlock('lkf');
    RAISE EXCEPTION 'force_unlock on a string accepted';
  EXCEPTION WHEN wrong_object_type THEN NULL;
  END;
  PERFORM kv.del('lkf');
  IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'kv_lock_app') THEN
    DROP OWNED BY kv_lock_app;
    DROP ROLE kv_lock_app;
  END IF;
END $$;
CREATE ROLE kv_lock_app;
GRANT USAGE ON SCHEMA kv TO kv_lock_app;
SET ROLE kv_lock_app;
DO $$
BEGIN
  ASSERT kv.lock('lkacl', 'a', interval '1 hour'), 'a role with USAGE can lock';
  BEGIN
    PERFORM kv.force_unlock('lkacl');
    RAISE EXCEPTION 'force_unlock allowed for a non-owner';
  EXCEPTION WHEN insufficient_privilege THEN NULL;
  END;
  ASSERT kv.unlock('lkacl', 'a');
END $$;
RESET ROLE;
DROP OWNED BY kv_lock_app;
DROP ROLE kv_lock_app;

-- WRONGTYPE and argument validation
DO $$
BEGIN
  PERFORM kv.del('lkz');
  PERFORM kv.zadd('lkz', 'm', 1);
  ASSERT NOT kv.lock('lkz', 'a', interval '1 second'), 'a sorted set key is not lockable';
  BEGIN
    PERFORM kv.unlock('lkz', 'a');
    RAISE EXCEPTION 'unlock on a sorted set accepted';
  EXCEPTION WHEN wrong_object_type THEN
    IF SQLERRM NOT LIKE '%WRONGTYPE%' THEN RAISE; END IF;
  END;
  BEGIN
    PERFORM kv.extend('lkz', 'a', interval '1 second');
    RAISE EXCEPTION 'extend on a sorted set accepted';
  EXCEPTION WHEN wrong_object_type THEN
    IF SQLERRM NOT LIKE '%WRONGTYPE%' THEN RAISE; END IF;
  END;
  ASSERT kv.zcard('lkz') = 1, 'the sorted set is untouched';
  PERFORM kv.del('lkz');

  BEGIN
    PERFORM kv.lock('lkv', 'a', interval '0 seconds');
    RAISE EXCEPTION 'zero lock ttl accepted';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
  BEGIN
    PERFORM kv.lock('lkv', 'a', interval '-1 second');
    RAISE EXCEPTION 'negative lock ttl accepted';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
  BEGIN
    PERFORM kv.extend('lkv', 'a', interval '0 seconds');
    RAISE EXCEPTION 'zero extend ttl accepted';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
  BEGIN
    PERFORM kv.set_nx('lkv', 'a', interval '0 seconds');
    RAISE EXCEPTION 'zero set_nx ttl accepted';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
  BEGIN
    PERFORM kv.lock('lkv', '', interval '1 second');
    RAISE EXCEPTION 'empty token accepted by lock';
  EXCEPTION WHEN invalid_parameter_value THEN
    IF SQLERRM NOT LIKE '%token%' THEN RAISE; END IF;
  END;
  BEGIN
    PERFORM kv.unlock('lkv', '');
    RAISE EXCEPTION 'empty token accepted by unlock';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
  BEGIN
    PERFORM kv.extend('lkv', '', interval '1 second');
    RAISE EXCEPTION 'empty token accepted by extend';
  EXCEPTION WHEN invalid_parameter_value THEN NULL;
  END;
  BEGIN
    PERFORM kv.lock(repeat('k', current_setting('pg_kv.max_key_bytes')::int + 1), 'a', interval '1 second');
    RAISE EXCEPTION 'oversized lock key accepted';
  EXCEPTION WHEN program_limit_exceeded THEN
    IF SQLERRM NOT LIKE '%max_key_bytes%' THEN RAISE; END IF;
  END;
  BEGIN
    PERFORM kv.lock('lkv', repeat('t', current_setting('pg_kv.max_value_bytes')::int + 1), interval '1 second');
    RAISE EXCEPTION 'oversized token accepted';
  EXCEPTION WHEN program_limit_exceeded THEN
    IF SQLERRM NOT LIKE '%max_value_bytes%' THEN RAISE; END IF;
  END;
  BEGIN
    PERFORM kv.set_xx('lkv', repeat('v', current_setting('pg_kv.max_value_bytes')::int + 1));
    RAISE EXCEPTION 'oversized set_xx value accepted';
  EXCEPTION WHEN program_limit_exceeded THEN NULL;
  END;
  ASSERT kv.lock('lkv', 'a', NULL) IS NULL, 'lock is strict: a NULL ttl returns NULL';
  ASSERT kv.get('lkv') IS NULL, 'and takes no lock';
  ASSERT NOT kv.unlock(repeat('k', 1000), 'a'), 'an oversized key holds no lock';
  ASSERT NOT kv.extend(repeat('k', 1000), 'a', interval '1 second'), 'an oversized key holds no lock';
END $$;

-- not transactional: a lock taken in a rolled-back transaction is still held
BEGIN;
SELECT kv.lock('lktx', 'a', interval '1 hour');
ROLLBACK;
DO $$ BEGIN ASSERT kv.unlock('lktx', 'a'), 'rolled-back lock is still held'; END $$;

-- locks are never evicted, even when everything around them is
DO $$
DECLARE
  cap bigint;
  ev0 bigint;
BEGIN
  PERFORM kv.flush();
  SELECT capacity, evictions INTO cap, ev0 FROM kv.stats();
  FOR i IN 1..200 LOOP
    ASSERT kv.lock('pin:' || i, 't' || i, interval '1 hour'), 'acquire pin:' || i;
  END LOOP;
  FOR i IN 1..cap + 5000 LOOP PERFORM kv.set('fill:' || i, 'v'); END LOOP;
  ASSERT (SELECT evictions FROM kv.stats()) > ev0, 'eviction happened';
  FOR i IN 1..200 LOOP
    ASSERT kv.get('pin:' || i) = 't' || i, 'lock evicted: pin:' || i;
  END LOOP;
  ASSERT kv.verify() <= cap, 'invariants under eviction with locks';
  ASSERT (SELECT locks FROM kv.stats()) = 200, 'stats count the locks';
  PERFORM kv.flush();
END $$;

SELECT kv.verify() AS verified;
SELECT 'locks OK' AS result;
