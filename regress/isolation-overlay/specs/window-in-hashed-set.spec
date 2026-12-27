# A window function inside the hashed IN / NOT IN set of a correlated subquery: the set is built at the first row that asks for it, and the
# window's own input is read inside that build.

setup
{
 CREATE TABLE wh_t (id int, g int);
 INSERT INTO wh_t SELECT i, i % 4 FROM generate_series(1, 20) i;
 CREATE TABLE wh_o (id int);
 INSERT INTO wh_o VALUES (1), (2), (30);
}
setup		{ ANALYZE wh_t; ANALYZE wh_o; }

teardown	{ DROP TABLE wh_t, wh_o; }

session s1
step in		{ SELECT o.id, (SELECT count(*) FROM wh_t WHERE o.id > 1 AND id IN (SELECT count(*) OVER () - id FROM wh_t)) AS n FROM wh_o o ORDER BY 1; }
step notin	{ SELECT o.id, (SELECT count(*) FROM wh_t WHERE o.id > 1 AND id NOT IN (SELECT sum(g) OVER (PARTITION BY g) FROM wh_t)) AS n FROM wh_o o ORDER BY 1; }
step sorted	{ SELECT o.id, (SELECT count(*) FROM wh_t WHERE o.id < 9 AND id IN (SELECT row_number() OVER (ORDER BY id) + 3 FROM wh_t)) AS n FROM wh_o o ORDER BY 1; }
step grouped	{ SELECT o.id, (SELECT count(*) FROM wh_t WHERE o.id > 1 AND id IN (SELECT count(*) OVER () + g FROM wh_t GROUP BY g)) AS n FROM wh_o o ORDER BY 1; }
step joined	{ SELECT o.id, (SELECT count(*) FROM wh_t WHERE o.id > 1 AND id IN (SELECT count(*) OVER () - a.id FROM wh_t a JOIN wh_t b USING (id))) AS n FROM wh_o o ORDER BY 1; }
step lateral	{ SELECT o.id, q.n FROM wh_o o, LATERAL (SELECT count(*) AS n FROM wh_t WHERE o.id > 1 AND id IN (SELECT count(*) OVER () - id FROM wh_t) OFFSET 0) q ORDER BY 1; }

permutation in notin sorted grouped joined lateral
