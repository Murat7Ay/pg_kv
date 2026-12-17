-- pg_kv 0.1.0 -> 1.0.0
--
-- Run with ALTER EXTENSION pg_kv UPDATE TO '1.0.0' after installing the 1.0.0
-- files and restarting PostgreSQL (the shared-memory layout changed: the cache
-- starts empty). See docs/MIGRATION.md.
\echo Use "ALTER EXTENSION pg_kv UPDATE TO '1.0.0'" to load this file. \quit

-- Refuse to update where pg_kv is not preloaded, as CREATE EXTENSION does.
DO $$
BEGIN
  IF NOT kv.preloaded() THEN
    RAISE EXCEPTION 'pg_kv must be loaded through shared_preload_libraries'
      USING ERRCODE = 'object_not_in_prerequisite_state',
            HINT = 'Add pg_kv to shared_preload_libraries in postgresql.conf and restart PostgreSQL.';
  END IF;
END
$$;

-- The 19 functions of 0.1.0 other than kv.stats() are unchanged. Everything
-- below is new in 1.0.0, in the order the 1.0.0 install script creates it.

CREATE  FUNCTION kv."hset"(
	"key" TEXT, /* & str */
	"field" TEXT, /* & str */
	"value" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hset_wrapper';

CREATE  FUNCTION kv."cms_incrby"(
	"key" TEXT, /* & str */
	"item" TEXT, /* & str */
	"increment" bigint /* i64 */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cms_incrby_wrapper';

CREATE  FUNCTION kv."_stats_base"() RETURNS TABLE (
	"entries" bigint,  /* i64 */
	"capacity" bigint,  /* i64 */
	"hits" bigint,  /* i64 */
	"misses" bigint,  /* i64 */
	"sets" bigint,  /* i64 */
	"evictions" bigint,  /* i64 */
	"expired" bigint,  /* i64 */
	"zset_members" bigint,  /* i64 */
	"zset_capacity" bigint,  /* i64 */
	"shmem_bytes" bigint,  /* i64 */
	"locks" bigint,  /* i64 */
	"locks_fullest_shard" bigint,  /* i64 */
	"lock_capacity_per_shard" bigint,  /* i64 */
	"lock_rejections" bigint,  /* i64 */
	"hash_fields" bigint,  /* i64 */
	"hash_capacity" bigint,  /* i64 */
	"set_members" bigint,  /* i64 */
	"set_capacity" bigint,  /* i64 */
	"expired_reclaimed" bigint,  /* i64 */
	"sweeper_runs" bigint,  /* i64 */
	"memory_used" bigint,  /* i64 */
	"memory_total" bigint,  /* i64 */
	"stats_reset" timestamp with time zone  /* Option < TimestampWithTimeZone > */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', '_stats_base_wrapper';

CREATE  FUNCTION kv."setbit"(
	"key" TEXT, /* & str */
	"offset" bigint, /* i64 */
	"value" INT /* i32 */
) RETURNS INT /* i32 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'setbit_wrapper';

CREATE  FUNCTION kv."sismember"(
	"key" TEXT, /* & str */
	"member" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'sismember_wrapper';

CREATE  FUNCTION kv."cf_reserve"(
	"key" TEXT, /* & str */
	"capacity" bigint /* i64 */
) RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_reserve_wrapper';

CREATE  FUNCTION kv."cf_exists"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_exists_wrapper';

CREATE  FUNCTION kv."bf_madd"(
	"key" TEXT, /* & str */
	"items" VARIADIC TEXT[] /* VariadicArray < '_, & str > */
) RETURNS bool[] /* Vec < bool > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_madd_wrapper';

CREATE  FUNCTION kv."hlen"(
	"key" TEXT /* & str */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hlen_wrapper';

CREATE  FUNCTION kv."_set_jsonb_text"(
	"key" TEXT, /* & str */
	"value" TEXT, /* & str */
	"ttl" interval DEFAULT NULL /* Option < Interval > */
) RETURNS void
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', '_set_jsonb_text_wrapper';

CREATE  FUNCTION kv."bf_add"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_add_wrapper';

CREATE  FUNCTION kv."lock"(
	"key" TEXT, /* & str */
	"token" TEXT, /* & str */
	"ttl" interval /* Interval */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'lock_wrapper';

CREATE  FUNCTION kv."get_bytea"(
	"key" TEXT /* & str */
) RETURNS bytea /* :: std :: option :: Option < Vec < u8 > > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'get_bytea_wrapper';

CREATE  FUNCTION kv."sadd"(
	"key" TEXT, /* & str */
	"member" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'sadd_wrapper';

CREATE  FUNCTION kv."set_nx"(
	"key" TEXT, /* & str */
	"value" TEXT, /* & str */
	"ttl" interval DEFAULT NULL /* Option < Interval > */
) RETURNS bool /* bool */
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'set_nx_wrapper';

CREATE  FUNCTION kv."cms_query"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cms_query_wrapper';

CREATE  FUNCTION kv."srem"(
	"key" TEXT, /* & str */
	"member" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'srem_wrapper';

CREATE  FUNCTION kv."cf_addnx"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_addnx_wrapper';

CREATE  FUNCTION kv."cf_del"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_del_wrapper';

CREATE  FUNCTION kv."bf_info"(
	"key" TEXT /* & str */
) RETURNS TABLE (
	"capacity" bigint,  /* i64 */
	"items" bigint,  /* i64 */
	"error_rate" double precision,  /* f64 */
	"hashes" INT,  /* i32 */
	"bits" bigint,  /* i64 */
	"size_bytes" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_info_wrapper';

CREATE  FUNCTION kv."topk_add"(
	"key" TEXT, /* & str */
	"items" VARIADIC TEXT[] /* VariadicArray < '_, & str > */
) RETURNS TEXT[] /* Vec < Option < String > > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'topk_add_wrapper';

CREATE  FUNCTION kv."set_xx"(
	"key" TEXT, /* & str */
	"value" TEXT, /* & str */
	"ttl" interval DEFAULT NULL /* Option < Interval > */
) RETURNS bool /* bool */
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'set_xx_wrapper';

CREATE  FUNCTION kv."topk_list"(
	"key" TEXT /* & str */
) RETURNS TABLE (
	"item" TEXT,  /* String */
	"count" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'topk_list_wrapper';

CREATE  FUNCTION kv."smembers"(
	"key" TEXT /* & str */
) RETURNS SETOF TEXT /* String */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'smembers_wrapper';

CREATE  FUNCTION kv."_get_jsonb_text"(
	"key" TEXT /* & str */
) RETURNS TEXT /* Option < String > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', '_get_jsonb_text_wrapper';

-- jsonb values keep PostgreSQL's jsonb semantics: the value is stored as its
-- canonical jsonb text and parsed again on read, so key order, duplicate keys
-- and numeric precision behave exactly as for a jsonb column.
CREATE FUNCTION kv.set_jsonb(key text, value jsonb, ttl interval DEFAULT NULL) RETURNS void
  LANGUAGE sql VOLATILE PARALLEL UNSAFE
  BEGIN ATOMIC SELECT kv._set_jsonb_text(key, value::text, ttl); END;
COMMENT ON FUNCTION kv.set_jsonb(text, jsonb, interval) IS
  'Stores a jsonb value under key, replacing any previous value and TTL, like kv.set.';
CREATE FUNCTION kv.get_jsonb(key text) RETURNS jsonb
  LANGUAGE sql VOLATILE PARALLEL UNSAFE
  BEGIN ATOMIC SELECT kv._get_jsonb_text(key)::jsonb; END;
COMMENT ON FUNCTION kv.get_jsonb(text) IS
  'The jsonb value stored by kv.set_jsonb, or NULL when the key is missing or expired.';

CREATE  FUNCTION kv."stats_by_type"() RETURNS TABLE (
	"kind" TEXT,  /* String */
	"keys" bigint,  /* i64 */
	"elements" bigint,  /* i64 */
	"memory_bytes" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'stats_by_type_wrapper';

CREATE  FUNCTION kv."hgetall"(
	"key" TEXT /* & str */
) RETURNS TABLE (
	"field" TEXT,  /* String */
	"value" TEXT  /* String */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hgetall_wrapper';

CREATE  FUNCTION kv."hincrby"(
	"key" TEXT, /* & str */
	"field" TEXT, /* & str */
	"delta" bigint DEFAULT 1 /* i64 */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hincrby_wrapper';

CREATE  FUNCTION kv."topk_info"(
	"key" TEXT /* & str */
) RETURNS TABLE (
	"k" INT,  /* i32 */
	"width" INT,  /* i32 */
	"depth" INT,  /* i32 */
	"decay" double precision,  /* f64 */
	"items" INT,  /* i32 */
	"item_bytes" INT,  /* i32 */
	"size_bytes" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'topk_info_wrapper';

CREATE  FUNCTION kv."topk_incrby"(
	"key" TEXT, /* & str */
	"item" TEXT, /* & str */
	"increment" bigint /* i64 */
) RETURNS TEXT /* Option < String > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'topk_incrby_wrapper';

CREATE  FUNCTION kv."scard"(
	"key" TEXT /* & str */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'scard_wrapper';

CREATE  FUNCTION kv."topk_query"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'topk_query_wrapper';

CREATE  FUNCTION kv."bitcount"(
	"key" TEXT, /* & str */
	"range_start" bigint DEFAULT 0, /* i64 */
	"range_end" bigint DEFAULT -1, /* i64 */
	"unit" TEXT DEFAULT 'byte' /* & str */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bitcount_wrapper';

CREATE  FUNCTION kv."cf_add"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_add_wrapper';

CREATE  FUNCTION kv."force_unlock"(
	"key" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'force_unlock_wrapper';

CREATE  FUNCTION kv."bf_exists"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_exists_wrapper';

CREATE  FUNCTION kv."hexists"(
	"key" TEXT, /* & str */
	"field" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hexists_wrapper';

CREATE  FUNCTION kv."bf_reserve"(
	"key" TEXT, /* & str */
	"error_rate" double precision, /* f64 */
	"capacity" bigint /* i64 */
) RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_reserve_wrapper';

CREATE  FUNCTION kv."pfcount"(
	"keys" VARIADIC TEXT[] /* VariadicArray < '_, String > */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pfcount_wrapper';

CREATE  FUNCTION kv."cf_count"(
	"key" TEXT, /* & str */
	"item" TEXT /* & str */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_count_wrapper';

CREATE  FUNCTION kv."unlock"(
	"key" TEXT, /* & str */
	"token" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'unlock_wrapper';

CREATE  FUNCTION kv."cms_info"(
	"key" TEXT /* & str */
) RETURNS TABLE (
	"width" INT,  /* i32 */
	"depth" INT,  /* i32 */
	"count" bigint,  /* i64 */
	"size_bytes" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cms_info_wrapper';

CREATE  FUNCTION kv."bf_card"(
	"key" TEXT /* & str */
) RETURNS bigint /* i64 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_card_wrapper';

CREATE  FUNCTION kv."pfmerge"(
	"dest" TEXT, /* & str */
	"sources" VARIADIC TEXT[] /* VariadicArray < '_, String > */
) RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pfmerge_wrapper';

CREATE  FUNCTION kv."getbit"(
	"key" TEXT, /* & str */
	"offset" bigint /* i64 */
) RETURNS INT /* i32 */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'getbit_wrapper';

CREATE  FUNCTION kv."pfadd"(
	"key" TEXT, /* & str */
	"elements" VARIADIC TEXT[] /* VariadicArray < '_, & str > */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'pfadd_wrapper';

CREATE  FUNCTION kv."topk_reserve"(
	"key" TEXT, /* & str */
	"k" INT, /* i32 */
	"width" INT DEFAULT 8, /* i32 */
	"depth" INT DEFAULT 7, /* i32 */
	"decay" double precision DEFAULT 0.9 /* f64 */
) RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'topk_reserve_wrapper';

CREATE  FUNCTION kv."set_bytea"(
	"key" TEXT, /* & str */
	"value" bytea, /* & [u8] */
	"ttl" interval DEFAULT NULL /* Option < Interval > */
) RETURNS void
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'set_bytea_wrapper';

CREATE  FUNCTION kv."_stats_regions"() RETURNS TABLE (
	"hyperloglogs" bigint,  /* i64 */
	"hyperloglog_capacity" bigint,  /* i64 */
	"bloom_filters" bigint,  /* i64 */
	"bloom_filter_capacity" bigint,  /* i64 */
	"cuckoo_filters" bigint,  /* i64 */
	"cuckoo_filter_capacity" bigint,  /* i64 */
	"count_min_sketches" bigint,  /* i64 */
	"count_min_sketch_capacity" bigint,  /* i64 */
	"topks" bigint,  /* i64 */
	"topk_capacity" bigint,  /* i64 */
	"bitmaps" bigint,  /* i64 */
	"bitmap_capacity" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', '_stats_regions_wrapper';

-- kv.stats() becomes a SQL function over kv._stats_base() and kv._stats_regions()
-- (pgrx returns at most 32 columns from one function). Its return type grows, so it is
-- dropped and created again: a view or function that depends on it must be dropped
-- first (the DROP fails, and the whole update with it, otherwise). The 0.1.0 columns
-- keep their names and order.
DROP FUNCTION kv.stats();
CREATE FUNCTION kv.stats() RETURNS TABLE (
  entries bigint,
  capacity bigint,
  hits bigint,
  misses bigint,
  sets bigint,
  evictions bigint,
  expired bigint,
  zset_members bigint,
  zset_capacity bigint,
  shmem_bytes bigint,
  locks bigint,
  locks_fullest_shard bigint,
  lock_capacity_per_shard bigint,
  lock_rejections bigint,
  hash_fields bigint,
  hash_capacity bigint,
  set_members bigint,
  set_capacity bigint,
  expired_reclaimed bigint,
  sweeper_runs bigint,
  memory_used bigint,
  memory_total bigint,
  stats_reset timestamptz,
  hyperloglogs bigint,
  hyperloglog_capacity bigint,
  bloom_filters bigint,
  bloom_filter_capacity bigint,
  cuckoo_filters bigint,
  cuckoo_filter_capacity bigint,
  count_min_sketches bigint,
  count_min_sketch_capacity bigint,
  topks bigint,
  topk_capacity bigint,
  bitmaps bigint,
  bitmap_capacity bigint
) LANGUAGE sql VOLATILE PARALLEL UNSAFE
  BEGIN ATOMIC SELECT * FROM kv._stats_base() b, kv._stats_regions() r; END;
COMMENT ON FUNCTION kv.stats() IS
  'Counters, gauges and capacities in one row. Columns are only ever appended, so SELECT * consumers keep working across versions. Counters (hits .. lock_rejections, expired_reclaimed, sweeper_runs) are cumulative since stats_reset; the rest are current values.';

CREATE  FUNCTION kv."cms_initbydim"(
	"key" TEXT, /* & str */
	"width" bigint, /* i64 */
	"depth" bigint /* i64 */
) RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cms_initbydim_wrapper';

CREATE  FUNCTION kv."cms_initbyprob"(
	"key" TEXT, /* & str */
	"error" double precision, /* f64 */
	"probability" double precision /* f64 */
) RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cms_initbyprob_wrapper';

CREATE  FUNCTION kv."bf_mexists"(
	"key" TEXT, /* & str */
	"items" VARIADIC TEXT[] /* VariadicArray < '_, & str > */
) RETURNS bool[] /* Vec < bool > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bf_mexists_wrapper';

CREATE  FUNCTION kv."bitpos"(
	"key" TEXT, /* & str */
	"bit" INT, /* i32 */
	"range_start" bigint DEFAULT 0, /* i64 */
	"range_end" bigint DEFAULT NULL, /* Option < i64 > */
	"unit" TEXT DEFAULT 'byte' /* & str */
) RETURNS bigint /* i64 */
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'bitpos_wrapper';

CREATE  FUNCTION kv."extend"(
	"key" TEXT, /* & str */
	"token" TEXT, /* & str */
	"ttl" interval /* Interval */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'extend_wrapper';

CREATE  FUNCTION kv."cf_info"(
	"key" TEXT /* & str */
) RETURNS TABLE (
	"capacity" bigint,  /* i64 */
	"items" bigint,  /* i64 */
	"deletes" bigint,  /* i64 */
	"buckets" bigint,  /* i64 */
	"bucket_size" INT,  /* i32 */
	"fingerprint_bits" INT,  /* i32 */
	"max_iterations" INT,  /* i32 */
	"size_bytes" bigint  /* i64 */
)
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'cf_info_wrapper';

CREATE  FUNCTION kv."hdel"(
	"key" TEXT, /* & str */
	"field" TEXT /* & str */
) RETURNS bool /* bool */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hdel_wrapper';

CREATE  FUNCTION kv."hget"(
	"key" TEXT, /* & str */
	"field" TEXT /* & str */
) RETURNS TEXT /* Option < String > */
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'hget_wrapper';

CREATE  FUNCTION kv."stats_reset"() RETURNS void
STRICT
LANGUAGE c /* Rust */
AS 'MODULE_PATHNAME', 'stats_reset_wrapper';

-- Owner-only, like kv.flush() and kv.verify().
REVOKE EXECUTE ON FUNCTION kv.force_unlock(text) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION kv.stats_reset() FROM PUBLIC;
