# A row of INTERSECT or EXCEPT that a later step has not finished with: a set-returning function or a join that fetches one
# row at a time, or a hash join whose build waits for the first outer row. The row has to be there again when the step goes on.

setup
{
 CREATE TABLE sr_t (a int PRIMARY KEY, b int NOT NULL);
 INSERT INTO sr_t SELECT i, i % 7 + 1 FROM generate_series(1, 1000) i;
 CREATE TABLE sr_d (a int, c int);
 INSERT INTO sr_d SELECT 1 + i % 3, i FROM generate_series(1, 9) i;
 CREATE FUNCTION sr_three() RETURNS SETOF int LANGUAGE plpgsql ROWS 3 AS $$ BEGIN RETURN NEXT 1; RETURN NEXT 2; RETURN NEXT 3; END $$;
 CREATE FUNCTION sr_each(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
  DECLARE c refcursor; r record;
  BEGIN
   OPEN c FOR EXECUTE q;
   LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; RETURN NEXT r::text; END LOOP;
   CLOSE c;
  END $$;
}
setup		{ ANALYZE sr_t; ANALYZE sr_d; }

teardown
{
 DROP TABLE sr_t, sr_d;
 DROP FUNCTION sr_three(), sr_each(text);
}

session s1
setup		{ BEGIN; SET LOCAL enable_nestloop = off; SET LOCAL enable_mergejoin = off; }
step sorted	{ SET LOCAL enable_hashagg = off; }
step srf	{ SELECT * FROM sr_each('SELECT a, generate_series(1, 2) FROM (SELECT a FROM sr_t WHERE a < 6 EXCEPT SELECT a FROM sr_t WHERE a = 3) x') r ORDER BY 1; }
step srfall	{ SELECT * FROM sr_each('SELECT b, generate_series(1, 2) FROM (SELECT b FROM sr_t WHERE a < 8 EXCEPT ALL SELECT b FROM sr_t WHERE a < 4) x') r ORDER BY 1; }
step join	{ SELECT * FROM sr_each('SELECT x.a, c FROM (SELECT a FROM sr_t WHERE a < 9 EXCEPT SELECT a FROM sr_t WHERE a = 2) x JOIN sr_d d ON x.a = d.a') r ORDER BY 1; }
step grouped	{ SELECT * FROM sr_each('SELECT b, count(*) FROM (SELECT b FROM sr_t WHERE a < 30 INTERSECT ALL SELECT b FROM sr_t WHERE a < 20) x GROUP BY b') r ORDER BY 1; }
step lazy	{ SELECT x.a, y FROM (SELECT a FROM sr_t WHERE a < 900 EXCEPT SELECT a FROM sr_t WHERE a = 2) x JOIN sr_three() f(y) ON x.a = f.y ORDER BY 1; }
step lazyall	{ SELECT x.a, y FROM (SELECT a FROM sr_t WHERE a < 900 INTERSECT ALL SELECT a FROM sr_t WHERE a < 800) x LEFT JOIN sr_three() f(y) ON x.a = f.y ORDER BY 1 LIMIT 4; }
teardown	{ ROLLBACK; }

permutation srf srfall join grouped lazy lazyall
permutation sorted srf srfall join grouped lazy lazyall
