\set k random(1, 50000)
\set s random(1, 1000000)
INSERT INTO zset_unlogged (member, score) VALUES ('m' || (:k)::text, (:s)::float8)
  ON CONFLICT (member) DO UPDATE SET score = EXCLUDED.score;
