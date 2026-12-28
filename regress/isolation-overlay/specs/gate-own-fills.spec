# A one-time filter of a correlated subquery reads what this outer row makes: the rows a plain (not hashed) ANY / ALL subquery keeps,
# a partitioned table pruned by this row's value, and a verdict of its own also where a LIMIT stopped the row before's join half way.

setup
{
 CREATE TABLE gf_t (id int, g int);
 INSERT INTO gf_t SELECT i, i % 4 FROM generate_series(1, 12) i;
 CREATE TABLE gf_o (id int);
 INSERT INTO gf_o SELECT generate_series(1, 4);
 CREATE TABLE gf_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE gf_p1 PARTITION OF gf_p FOR VALUES FROM (1) TO (5);
 CREATE TABLE gf_p2 PARTITION OF gf_p FOR VALUES FROM (5) TO (100);
 INSERT INTO gf_p SELECT i, i % 4 FROM generate_series(1, 12) i;
}
setup		{ ANALYZE gf_t; ANALYZE gf_o; ANALYZE gf_p; }

teardown	{ DROP TABLE gf_t, gf_o, gf_p; }

session s1
setup		{ SET statement_timeout = '20s'; }
step any	{ SELECT id, EXISTS (SELECT WHERE id >= ANY (SELECT id)) FROM gf_t ORDER BY 1; }
step all	{ SELECT id, (SELECT 1 WHERE id <> ALL (SELECT id)) FROM gf_t ORDER BY 1; }
step limited	{ SELECT t.id, l.n FROM gf_t t CROSS JOIN LATERAL (SELECT 1 AS n WHERE t.id <> ALL (SELECT t.id) LIMIT 3) l ORDER BY 1; }
step distinct	{ SELECT id, (SELECT 1 WHERE id < ALL (SELECT DISTINCT o.id + gf_t.g FROM gf_o o)) FROM gf_t ORDER BY 1; }
step inside	{ SELECT t.id, l.id FROM gf_t t CROSS JOIN LATERAL (SELECT WHERE t.id = (SELECT t.g WHERE t.g <> ALL (SELECT t.id))) x CROSS JOIN gf_o l ORDER BY 1, 2; }
step pruned	{ SELECT t.id, EXISTS (SELECT FROM gf_o WHERE 1 = (SELECT count(*) FROM gf_p p WHERE p.id = t.id)) FROM gf_t t ORDER BY 1; }
step prunedlimit	{ SELECT t.id, (SELECT o.id FROM gf_o o WHERE (SELECT p.id FROM gf_p p WHERE p.id = t.id) > 0 ORDER BY 1 LIMIT 1) FROM gf_t t ORDER BY 1; }
step stopped	{ SELECT t.id, (SELECT count(*) FROM (SELECT 1 FROM gf_o a JOIN gf_o b ON t.g IN (SELECT 1) LIMIT 1) z) FROM gf_t t ORDER BY 1; }
step stoppedexists	{ SELECT t.id, (SELECT EXISTS (SELECT FROM gf_t a JOIN gf_t b ON a.g = t.g AND t.id IN (SELECT t.id WHERE t.id = 6))) FROM gf_t t ORDER BY 1; }

permutation any
permutation all
permutation limited
permutation distinct
permutation inside
permutation pruned
permutation prunedlimit
permutation stopped
permutation stoppedexists
