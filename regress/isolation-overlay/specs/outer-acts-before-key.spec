# An index key computed from each outer row, where the outer side acts for every row: the statement runs, and
# when the key of the third row raises, the outer side has acted three times, never for a row further on.

setup
{
  CREATE TABLE near (id int, p point);
  INSERT INTO near SELECT g, point(g % 50, g % 31) FROM generate_series(1, 900) g;
  CREATE INDEX near_p ON near USING gist (p);
  CREATE TABLE rows AS SELECT g FROM generate_series(1, 3000) g;
  CREATE SEQUENCE acts;
  CREATE FUNCTION noisy(n int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'row %', n; RETURN n; END $$;
}

setup { VACUUM ANALYZE near; }

teardown
{
  DROP TABLE near, rows;
  DROP SEQUENCE acts;
  DROP FUNCTION noisy(int);
}

session s1
setup        { SET enable_seqscan = off; SET enable_bitmapscan = off; }
step series  { SELECT g, EXISTS (SELECT FROM near WHERE p <@ circle(point(g * 13, g * 5), 1)) FROM generate_series(1, 4) g; }
step random  { SELECT g FROM rows WHERE g < 5 AND random() < 2 AND EXISTS (SELECT FROM near WHERE p <@ circle(point(g * 13, g * 5), 1)); }
step locked  { SELECT g, EXISTS (SELECT FROM near WHERE p <@ circle(point(g * 13, g * 5), 1)) FROM (SELECT g FROM rows WHERE g < 5 FOR UPDATE) q; }
step union   { SELECT g, (SELECT id FROM near ORDER BY p <-> point(g * 13, g * 5) LIMIT 1) FROM (SELECT g FROM rows WHERE g < 3 UNION ALL SELECT -g FROM rows WHERE g < 3) u; }
step two     { SELECT g, EXISTS (SELECT FROM near WHERE p <@ circle(point(12 / (3 - g), 5), 1)) FROM (SELECT noisy(g) g FROM rows OFFSET 0) q LIMIT 2; }
step fails   { SELECT g, EXISTS (SELECT FROM near WHERE p <@ circle(point(12 / (3 - g), 5), 1)) FROM (SELECT noisy(g) g FROM rows OFFSET 0) q; }
step listed  { SELECT g, EXISTS (SELECT FROM near WHERE p <@ circle(point(12 / (3 - g), 5), 1)) FROM (SELECT (nextval('acts') * 0 + g)::int g FROM rows OFFSET 0) q; }
step filter  { SELECT g FROM rows WHERE nextval('acts') > 0 AND EXISTS (SELECT FROM near WHERE p <@ circle(point(12 / (3 - g), 5), 1)); }
step acted   { SELECT nextval('acts'); }

permutation series random locked union two fails listed acted filter acted
