# A CTE that is a union whose first arm reads another CTE, which the statement reads too: the shared table is made once, in program order, and
# held until the CTE's last reader. In `both` and `between` the shared CTE is a union itself: its arms fill one table. In `third` and `fourth` that
# reader is a CTE too, which the statement asks for its row only after its own last use of the shared one.

setup
{
 CREATE TABLE us_i (id int PRIMARY KEY, g int);
 INSERT INTO us_i SELECT i, i % 4 + 1 FROM generate_series(1, 400) i;
 CREATE TABLE us_t (id int, g int);
 INSERT INTO us_t SELECT i, i % 4 + 1 FROM generate_series(1, 20) i;
 CREATE TABLE us_c (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE us_c1 PARTITION OF us_c FOR VALUES FROM (1) TO (10);
 CREATE TABLE us_c2 PARTITION OF us_c FOR VALUES FROM (10) TO (20);
 INSERT INTO us_c VALUES (1, 3), (12, 2);
}
setup		{ ANALYZE us_i; ANALYZE us_t; ANALYZE us_c; }

teardown	{ DROP TABLE us_i, us_t, us_c; }

session s1
step thrice	{ SELECT count(*), sum(id), sum(c) FROM (WITH u0 AS (SELECT id FROM us_i UNION SELECT g FROM us_t), u1 AS (SELECT id, (SELECT count(*) FROM u0 WHERE id = q.id) AS g FROM us_i q UNION ALL SELECT id, g FROM us_c) SELECT id, (SELECT count(*) FROM u1) FROM us_t UNION ALL SELECT id, 1 FROM u0 UNION ALL SELECT id, g FROM u1) s(id, c); }
step twice	{ SELECT count(*), sum(id), sum(c) FROM (WITH u0 AS (SELECT id FROM us_i UNION SELECT g FROM us_t), u1 AS MATERIALIZED (SELECT id, (SELECT count(*) FROM u0 WHERE id = q.id) AS g FROM us_i q UNION ALL SELECT id, g FROM us_c) SELECT id, (SELECT count(*) FROM u1) FROM us_t UNION ALL SELECT id, 1 FROM u0) s(id, c); }
step once	{ SELECT count(*), sum(id), sum(c) FROM (WITH u0 AS (SELECT id FROM us_i UNION SELECT g FROM us_t), u1 AS MATERIALIZED (SELECT id, (SELECT count(*) FROM u0 WHERE id = q.id) AS g FROM us_i q UNION ALL SELECT id, g FROM us_c) SELECT id, (SELECT count(*) FROM u1) FROM u0) s(id, c); }
step loop	{ DO $$ DECLARE r record; n int := 0; s bigint := 0; BEGIN FOR r IN WITH u0 AS (SELECT id FROM us_i UNION SELECT g FROM us_t), u1 AS (SELECT id, (SELECT count(*) FROM u0 WHERE id = q.id) AS g FROM us_i q UNION ALL SELECT id, g FROM us_c) SELECT id, (SELECT count(*) FROM u1) FROM us_t UNION ALL SELECT id, 1 FROM u0 UNION ALL SELECT id, g FROM u1 LOOP n := n + 1; s := s + r.id; END LOOP; RAISE NOTICE '% %', n, s; END $$; }
step first	{ DO $$ DECLARE c CURSOR FOR WITH u0 AS (SELECT id FROM us_i UNION SELECT g FROM us_t), u1 AS MATERIALIZED (SELECT id, (SELECT count(*) FROM u0 WHERE id = q.id) AS g FROM us_i q UNION ALL SELECT id, g FROM us_c) SELECT id, (SELECT count(*) FROM u1) FROM us_t UNION ALL SELECT id, 1 FROM u0; r record; BEGIN OPEN c; FETCH c INTO r; RAISE NOTICE '%', r.count; CLOSE c; END $$; }
step both	{ WITH u0(id, g) AS (SELECT 1, 1 UNION ALL SELECT 2, 2 UNION ALL SELECT 3, 3), u1 AS MATERIALIZED (SELECT id, g FROM u0 UNION ALL SELECT id, g FROM us_c) SELECT q.id, (SELECT count(*) FROM u0 WHERE id = q.id), (SELECT sum(id) FROM u1) FROM us_t q WHERE id < 5 ORDER BY 1; }
step between	{ WITH u0(id, g) AS (SELECT 1, 1 UNION ALL SELECT 2, 2 UNION ALL SELECT 3, 3), u1 AS MATERIALIZED (SELECT id, g FROM us_t UNION ALL SELECT id, g FROM u0 UNION ALL SELECT id, g FROM us_i) SELECT a.id, (SELECT sum(id) FROM u1) FROM u0 a; }
step third	{ WITH u0(id) AS (SELECT g FROM us_t EXCEPT SELECT 3), u1 AS MATERIALIZED (SELECT id FROM u0 UNION ALL SELECT id FROM us_t), u2 AS MATERIALIZED (SELECT count(*) FROM u1) SELECT (SELECT count FROM u2), u0.id FROM u0 JOIN us_t t ON t.id = u0.id ORDER BY 2; }
step fourth	{ WITH u0(id) AS (SELECT g FROM us_t EXCEPT SELECT 3), u1 AS MATERIALIZED (SELECT id FROM u0 UNION ALL SELECT id FROM us_t), u2 AS MATERIALIZED (SELECT id, count(*) AS c FROM u1 GROUP BY id), u3 AS MATERIALIZED (SELECT max(c) AS m FROM u2) SELECT (SELECT m FROM u3), u0.id FROM u0 JOIN us_t t ON t.id = u0.id ORDER BY 2; }

permutation thrice twice once loop first both between third fourth
