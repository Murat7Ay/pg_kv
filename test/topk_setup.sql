-- Helper for topk_stress.sql: kv.topk_add that first creates a missing Top-K
-- (k 3, 20 x 3 buckets, which fits a 2048-byte block), since the stress run
-- deletes and expires them under load. Returns NULL when the structure
-- vanished again in between.
CREATE OR REPLACE FUNCTION public.kv_test_topk_add(k text, item text) RETURNS text[]
LANGUAGE plpgsql AS $$
BEGIN
  RETURN kv.topk_add(k, item);
EXCEPTION WHEN undefined_object THEN
  BEGIN
    PERFORM kv.topk_reserve(k, 3, 20, 3);
  EXCEPTION WHEN duplicate_object THEN NULL;
  END;
  BEGIN
    RETURN kv.topk_add(k, item);
  EXCEPTION WHEN undefined_object THEN RETURN NULL;
  END;
END $$;
