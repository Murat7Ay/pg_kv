-- 32 clients set random bits of 0..79999 in one bitmap (eight to a byte, so
-- clients race on the same bytes) and record each offset in an ordinary key.
-- Afterwards the bitmap must hold exactly the recorded offsets: a lost
-- read-modify-write of a byte would drop a neighbour's bit.
\set a random(0, 79999)
SELECT kv.setbit('bt-b', :a, 1);
SELECT kv.set('bt-o-' || :a, '1');
