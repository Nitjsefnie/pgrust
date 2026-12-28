# The right side of a set operation whose left side is empty never runs, as in PostgreSQL: its one-time filter is not asked, so a hashed
# subquery it would ask is not missing and a division in it raises nothing.

setup
{
 CREATE TABLE sg_t (id int, g int);
 INSERT INTO sg_t SELECT i, i % 4 FROM generate_series(1, 9) i;
 CREATE TABLE sg_o (id int);
 INSERT INTO sg_o SELECT generate_series(1, 4);
 CREATE TABLE sg_r (id int);
 INSERT INTO sg_r SELECT generate_series(1, 14);
 CREATE TABLE sg_j (id int, g int);
 INSERT INTO sg_j SELECT i, i % 7 FROM generate_series(1, 30) i;
}
setup		{ ANALYZE sg_t; ANALYZE sg_o; ANALYZE sg_r; ANALYZE sg_j; }

teardown	{ DROP TABLE sg_t, sg_o, sg_r, sg_j; }

session s1
setup		{ SET statement_timeout = '20s'; }
step except	{ SET enable_hashagg = off; SELECT t.id, EXISTS (SELECT id FROM sg_o WHERE t.id > 1 EXCEPT SELECT id FROM sg_o WHERE t.g IN (SELECT t.id)) FROM sg_t t ORDER BY 1; }
step intersect	{ SET enable_hashagg = off; SELECT t.id, EXISTS (SELECT id FROM sg_o WHERE t.id > 1 INTERSECT SELECT id FROM sg_o WHERE t.g IN (SELECT t.id)) FROM sg_t t ORDER BY 1; }
step textkey	{ SET enable_hashagg = off; SELECT t.id, EXISTS (SELECT id FROM sg_o WHERE t.id > 1 EXCEPT SELECT id FROM sg_o WHERE 'x' || t.g IN (SELECT 'x' || t.id)) FROM sg_t t ORDER BY 1; }
step division	{ SELECT t.id, EXISTS (SELECT id FROM sg_o WHERE t.id > 1 EXCEPT SELECT id FROM sg_o WHERE 10 / (t.id - 1) > 3) FROM sg_t t ORDER BY 1; }

session s2
setup		{ SET statement_timeout = '20s'; }
step joined	{ SELECT a.id, b.id FROM sg_j a JOIN sg_j b ON b.id = a.id + 1 WHERE EXISTS (SELECT id FROM sg_r WHERE a.id > 1 EXCEPT SELECT id FROM sg_r WHERE 10 / (a.id - 1) > 3); }
step joinedin	{ SELECT a.id, b.id FROM sg_j a JOIN sg_j b ON b.id = a.id + 1 WHERE EXISTS (SELECT id FROM sg_r WHERE a.id % 2 = 0 INTERSECT SELECT id FROM sg_r WHERE a.g IN (SELECT a.id)); }

permutation except
permutation intersect
permutation textkey
permutation division
permutation joined
permutation joinedin
