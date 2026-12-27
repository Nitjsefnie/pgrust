# A set operation over a join inside the hash build of a correlated subquery: the join's inputs read no outer row, so they are sorted
# or hashed once, for every outer row.

setup
{
 CREATE TABLE sf_o (id int, x text, n numeric(10,2));
 INSERT INTO sf_o VALUES (3, 'x3', 4.5), (12, 'x3', 18), (1, NULL, 2), (NULL, 'x5', 3);
 CREATE TABLE sf_t (id int, x text, n numeric(10,2));
 INSERT INTO sf_t SELECT i, 'x' || i % 9, i * 1.5 FROM generate_series(1, 40) i;
}
setup		{ ANALYZE sf_o; ANALYZE sf_t; }

teardown	{ DROP TABLE sf_o, sf_t; }

session s1
step nohash	{ SET enable_hashjoin = off; }
step nomerge	{ SET enable_hashjoin = on; SET enable_mergejoin = off; }
step exall	{ SELECT t.id, (SELECT count(q.n) FROM sf_t b LEFT JOIN ((SELECT a.id, t.n FROM sf_o a JOIN sf_o c ON a.id = c.id) EXCEPT ALL (SELECT id, t.n FROM sf_o WHERE id = 1)) q ON b.id = q.id) AS n FROM sf_t t WHERE t.id < 4 ORDER BY 1; }
step inall	{ SELECT t.id, (SELECT count(q.n) FROM sf_t b LEFT JOIN ((SELECT id, t.n FROM sf_o) INTERSECT ALL (SELECT a.id, t.n FROM sf_o a JOIN sf_o c ON a.id = c.id)) q ON b.id = q.id) AS n FROM sf_t t WHERE t.id < 4 ORDER BY 1; }
step full	{ SELECT t.id, (SELECT max(b.x) FROM sf_t b LEFT JOIN ((SELECT a.id, c.x, t.n FROM sf_o a FULL JOIN sf_o c ON a.id = c.id) EXCEPT ALL (SELECT id, x, t.n FROM sf_o WHERE id > 5)) q ON b.id = q.id WHERE q.n IS NOT NULL) AS x FROM sf_t t WHERE t.id < 4 ORDER BY 1; }
step empty	{ SELECT t.id, (SELECT count(q.n) FROM sf_t b LEFT JOIN ((SELECT id, t.n FROM sf_o WHERE t.id > 2) INTERSECT ALL (SELECT a.id, t.n FROM sf_o a JOIN sf_o c ON a.id = c.id)) q ON b.id = q.id) AS n FROM sf_t t WHERE t.id < 5 ORDER BY 1; }

permutation exall inall full empty
permutation nohash exall inall full empty
permutation nomerge exall inall empty
