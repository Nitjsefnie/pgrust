# A condition on the outer row alone, in a correlated subquery over a join, a sort or an aggregate: it is checked once per outer row, with that
# row's value. The hash build and the sort below it run once, ahead of the first outer row: checked there, over a column that has no value yet,
# it ended the server (text), gave wrong rows (integer), and let a row security policy show the rows it hides.

setup
{
 CREATE TABLE go_t (id int, x text);
 INSERT INTO go_t SELECT i, 'x' || i % 9 FROM generate_series(1, 20) i;
 CREATE TABLE go_b (id int, x text);
 INSERT INTO go_b SELECT i, 'x' || i % 9 FROM generate_series(1, 400) i;
 CREATE TABLE go_docs (id int, secret bool);
 INSERT INTO go_docs SELECT i, i % 3 = 0 FROM generate_series(1, 12) i;
 CREATE ROLE regress_go_reader;
 GRANT SELECT ON go_t, go_b, go_docs TO regress_go_reader;
 ALTER TABLE go_docs ENABLE ROW LEVEL SECURITY;
 CREATE POLICY p ON go_docs USING (id > (SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x WHERE go_docs.secret));
}
setup		{ ANALYZE go_t; ANALYZE go_b; ANALYZE go_docs; }

teardown	{ DROP TABLE go_t, go_b, go_docs; DROP ROLE regress_go_reader; }

session s1
step policy	{ SET ROLE regress_go_reader; SELECT id, secret FROM go_docs ORDER BY id; RESET ROLE; }
step int	{ SELECT sum((SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x WHERE t.id = 5)) FROM go_t t; }
step divides	{ SELECT sum((SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x WHERE 6 / t.id > 5)) FROM go_t t; }
step raises	{ SELECT sum((SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x AND 1 / (u.id - 5) >= 0 WHERE t.id = 99)) FROM go_t t; }
step text	{ SELECT sum((SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x WHERE t.x = 'x5')) FROM go_t t; }
step sort	{ SELECT sum((SELECT count(*) FROM (SELECT id FROM go_t ORDER BY x LIMIT 7) c WHERE t.x = 'x5')) FROM go_t t; }
step agg	{ SELECT sum((SELECT count(*) FROM (SELECT id, count(*) FROM go_t GROUP BY id) c WHERE t.x = 'x5')) FROM go_t t; }
step setop	{ SELECT sum((SELECT count(*) FROM (SELECT id FROM go_t EXCEPT SELECT id FROM go_b WHERE id < 9) c WHERE t.x = 'x5')) FROM go_t t; }
step lateral	{ SELECT t.id, l.c FROM go_t t LEFT JOIN LATERAL (SELECT count(*) c FROM go_b b JOIN go_t u ON b.x = u.x WHERE t.x = 'x5') l ON true WHERE t.id < 7 ORDER BY 1; }
step nested	{ SELECT t.id, (SELECT sum((SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x WHERE t.x = 'x5' AND o.id = 3)) FROM go_docs o) AS n FROM go_t t WHERE t.id < 7 ORDER BY 1; }
step initplan	{ SELECT sum((SELECT count(*) FROM go_b b JOIN go_t u ON b.x = u.x WHERE (SELECT max(o.id) > t.id FROM go_docs o))) FROM go_t t; }

permutation policy int divides raises text sort agg setop lateral nested initplan
