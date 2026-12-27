# A hash join whose build may raise is built at the first outer row. That row can come from a later arm of an Append: the
# arm's groups have to outlive the stop for the build.

setup
{
 CREATE TABLE la_t (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE la_t1 PARTITION OF la_t FOR VALUES FROM (0) TO (1000);
 CREATE TABLE la_t2 PARTITION OF la_t FOR VALUES FROM (1000) TO (2000);
 CREATE TABLE la_t3 PARTITION OF la_t FOR VALUES FROM (2000) TO (3000);
 INSERT INTO la_t SELECT i, i % 11 FROM generate_series(1, 2999) i;
 CREATE FUNCTION la_three() RETURNS SETOF int LANGUAGE plpgsql ROWS 3 AS $$ BEGIN RETURN NEXT 1; RETURN NEXT 2; RETURN NEXT 3; END $$;
}
setup		{ ANALYZE la_t; }

teardown
{
 DROP TABLE la_t;
 DROP FUNCTION la_three();
}

session s1
setup		{ BEGIN; SET LOCAL enable_nestloop = off; SET LOCAL enable_mergejoin = off; }
step sorted	{ SET LOCAL enable_hashagg = off; }
step grouped	{ SELECT x.id % 5 AS k, count(*), sum(x.g) FROM la_t x JOIN la_three() f(y) ON x.g = f.y WHERE x.id + 0 > 2100 GROUP BY 1 ORDER BY 1; }
step distinct	{ SELECT DISTINCT x.g FROM la_t x JOIN la_three() f(y) ON x.g = f.y WHERE x.id + 0 > 2100 ORDER BY 1; }
step union	{ SELECT x.g, count(*) FROM (SELECT id, g FROM la_t1 WHERE g < 0 UNION ALL SELECT id, g FROM la_t2 UNION ALL SELECT id, g FROM la_t3) x JOIN la_three() f(y) ON x.g = f.y GROUP BY 1 ORDER BY 1; }
step plain	{ SELECT count(*), sum(x.g) FROM la_t x JOIN la_three() f(y) ON x.g = f.y WHERE x.id + 0 > 2100; }
teardown	{ ROLLBACK; }

permutation grouped distinct union plain
permutation sorted grouped distinct union plain
