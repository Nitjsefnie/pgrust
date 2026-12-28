# A one-time filter below an aggregate of a correlated subquery runs after what its ANY / ALL subquery reads was made for this outer row:
# a WITH query, a kept expression, a partitioned table.

setup
{
 CREATE TABLE gm_t (id int, g int);
 INSERT INTO gm_t SELECT i, i % 4 FROM generate_series(1, 12) i;
 CREATE TABLE gm_o (id int, g int);
 INSERT INTO gm_o SELECT i, i % 4 FROM generate_series(1, 4) i;
 CREATE TABLE gm_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE gm_p1 PARTITION OF gm_p FOR VALUES FROM (1) TO (5);
 CREATE TABLE gm_p2 PARTITION OF gm_p FOR VALUES FROM (5) TO (100);
 INSERT INTO gm_p SELECT i, i % 4 FROM generate_series(1, 12) i;
}
setup		{ ANALYZE gm_t; ANALYZE gm_o; ANALYZE gm_p; }

teardown	{ DROP TABLE gm_t, gm_o, gm_p; }

session s1
setup		{ SET statement_timeout = '20s'; }
step with	{ SELECT id, (SELECT count(*) FROM gm_t b WHERE a.g <> ALL (WITH w AS MATERIALIZED (SELECT o.id v FROM gm_o o WHERE o.g = a.g) SELECT v FROM w)) FROM gm_t a ORDER BY 1; }
step grouped	{ SELECT id, EXISTS (SELECT count(*) FROM gm_t b WHERE a.g <> ALL (SELECT a.id) GROUP BY b.g) FROM gm_t a ORDER BY 1; }
step parts	{ SELECT id, (SELECT count(*) FROM gm_o WHERE a.id >= ANY (SELECT p.id FROM gm_p p WHERE p.id = a.id AND p.g <> 1)) FROM gm_t a ORDER BY 1; }

permutation with
permutation grouped
permutation parts
