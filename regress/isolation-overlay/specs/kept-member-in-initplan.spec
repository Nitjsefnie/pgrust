# A correlated subquery inside an InitPlan keeps what no outer row changes, a sorted DISTINCT of a partitioned table, for every outer row, not
# for the first ones alone.

setup
{
 CREATE TABLE ki_t (id int, g int);
 INSERT INTO ki_t SELECT i, i % 5 FROM generate_series(1, 60) i;
 CREATE TABLE ki_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE ki_p1 PARTITION OF ki_p FOR VALUES FROM (0) TO (20);
 CREATE TABLE ki_p2 PARTITION OF ki_p FOR VALUES FROM (20) TO (100);
 INSERT INTO ki_p SELECT * FROM ki_t;
}
setup		{ ANALYZE ki_t; ANALYZE ki_p; }

teardown	{ DROP TABLE ki_p, ki_t; }

session s1
step nohash	{ SET enable_hashjoin = off; }
step nomerge	{ SET enable_hashjoin = on; SET enable_mergejoin = off; }
step alone	{ SELECT k, (SELECT count(*) FROM ki_t t JOIN (SELECT DISTINCT id FROM ki_p WHERE id < (SELECT 30)) p ON p.id = t.id WHERE t.id <= k) AS c FROM (VALUES (25), (24), (23), (5), (22)) o (k) ORDER BY 1; }
step init	{ SELECT (SELECT sum(c) FROM (SELECT (SELECT count(*) FROM ki_t t JOIN (SELECT DISTINCT id FROM ki_p WHERE id < (SELECT 30)) p ON p.id = t.id WHERE t.id <= k) AS c FROM (VALUES (25), (24), (23), (5), (22)) o (k)) s) AS c; }
step empty	{ SELECT (SELECT sum(c) FROM (SELECT (SELECT count(*) FROM ki_t t JOIN (SELECT DISTINCT id FROM ki_p WHERE id < (SELECT 30)) p ON p.id = t.id WHERE t.id <= k) AS c FROM (VALUES (0), (0), (25)) o (k)) s) AS c; }
step setop	{ SELECT (SELECT sum(c) FROM (SELECT (SELECT count(*) FROM (SELECT id, g FROM ki_t WHERE id < k EXCEPT SELECT t.id, t.g FROM ki_t t JOIN (SELECT DISTINCT id FROM ki_p WHERE id < (SELECT 30)) p ON p.id = t.id WHERE t.id < k - 3) q) AS c FROM (VALUES (25), (24), (23), (5), (22)) o (k)) s) AS c; }
step cte	{ WITH c AS MATERIALIZED (SELECT k, (SELECT count(*) FROM ki_t t JOIN (SELECT DISTINCT id FROM ki_p WHERE id < (SELECT 30)) p ON p.id = t.id WHERE t.id <= k) AS c FROM (VALUES (25), (24), (23), (5), (22)) o (k)) SELECT x.k, x.c, (SELECT sum(c) FROM c) AS s FROM c x ORDER BY 1; }

permutation alone init empty setop cte
permutation nohash alone init empty setop cte
permutation nomerge alone init empty setop cte
