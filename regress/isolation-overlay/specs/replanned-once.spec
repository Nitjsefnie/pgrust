# A write whose first plan the compiled engine takes without a recheck is planned under other settings too, but not at
# each execution: the session knows how that search ended.

setup
{
 CREATE TABLE rpo_t (a int, b int, c int, PRIMARY KEY (a, b));
 INSERT INTO rpo_t SELECT g % 100, g, g FROM generate_series(1, 5000) g;
 CREATE TABLE rpo_p (a int PRIMARY KEY, n text UNIQUE);
 INSERT INTO rpo_p SELECT g, 'p' || g FROM generate_series(0, 99) g;
 CREATE TABLE rpo_s (p text);
 INSERT INTO rpo_s VALUES ('p7'), ('none%');
 ANALYZE rpo_t, rpo_p, rpo_s;
 CREATE FUNCTION rpo_memory(q text) RETURNS int8 LANGUAGE plpgsql AS $$ DECLARE r json; BEGIN EXECUTE 'EXPLAIN (MEMORY, FORMAT JSON) ' || q INTO r; RETURN r->0->'Planning'->>'Memory Used'; END $$;
}

teardown
{
 DROP TABLE rpo_t, rpo_p, rpo_s;
 DROP FUNCTION rpo_memory(text);
}

session s
step memory
{
 SELECT n, rpo_memory(w) IS NOT NULL AS first, rpo_memory(w) < 6 * rpo_memory(r) AS second FROM (VALUES
  ('exists', 'DELETE FROM rpo_t t WHERE EXISTS (SELECT 1 FROM rpo_p p WHERE p.a = t.a AND EXISTS (SELECT 1 FROM rpo_s s WHERE p.n ILIKE s.p)) RETURNING 1',
   'SELECT 1 FROM rpo_t t WHERE EXISTS (SELECT 1 FROM rpo_p p WHERE p.a = t.a AND EXISTS (SELECT 1 FROM rpo_s s WHERE p.n ILIKE s.p))'),
  ('pairs', 'DELETE FROM rpo_t t USING unnest(ARRAY[''p1'', ''p2''], ARRAY[1, 2]) d(n, b), rpo_p p WHERE p.n = d.n AND t.a = p.a AND t.b = d.b',
   'SELECT 1 FROM rpo_t t, unnest(ARRAY[''p1'', ''p2''], ARRAY[1, 2]) d(n, b), rpo_p p WHERE p.n = d.n AND t.a = p.a AND t.b = d.b')) v(n, w, r);
}

permutation memory
