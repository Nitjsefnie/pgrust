# A lateral subquery that depends on two outer rows at once, the whole of it inside a scalar subquery: it runs when both rows are there,
# never at the outer one alone.

setup
{
 CREATE TABLE ls_t (id int, x text, g int);
 INSERT INTO ls_t SELECT i, 'x' || i % 9, i % 4 + 1 FROM generate_series(1, 20) i;
 CREATE TABLE ls_p (id int, x text, g int) PARTITION BY RANGE (id);
 CREATE TABLE ls_p1 PARTITION OF ls_p FOR VALUES FROM (0) TO (10);
 CREATE TABLE ls_p2 PARTITION OF ls_p FOR VALUES FROM (10) TO (100);
 INSERT INTO ls_p SELECT * FROM ls_t;
 CREATE TABLE ls_c (id int, x text, g int);
 INSERT INTO ls_c VALUES (1, 'x1', 5), (12, 'x3', 3), (25, NULL, 9);
}
setup		{ ANALYZE ls_t; ANALYZE ls_p; ANALYZE ls_c; }

teardown	{ DROP TABLE ls_p, ls_t, ls_c; }

session s1
step gate	{ SELECT (SELECT sum(a.id) FROM ls_t a WHERE a.g IN (SELECT t.g FROM ls_c c LEFT JOIN LATERAL (SELECT DISTINCT b.id, length(c.x) AS l FROM ls_t b WHERE a.x >= a.x) d ON true JOIN ls_t t ON c.x = t.x)) AS s; }
step prune	{ SELECT (SELECT count(*) FROM ls_t a WHERE a.g IN (SELECT c.g FROM ls_c c LEFT JOIN LATERAL (SELECT DISTINCT b.id FROM ls_p b WHERE a.x >= 'x1' AND b.id <= c.id) d ON true WHERE c.id > a.id)) AS n; }
step column	{ SELECT (SELECT count(*) FROM ls_t a WHERE a.g IN (SELECT c.g FROM ls_c c LEFT JOIN LATERAL (SELECT DISTINCT b.id FROM ls_p b WHERE a.x >= b.x AND b.id <= c.id) d ON true WHERE c.id > a.id)) AS n; }
step plain	{ SELECT count(*) FROM ls_t a WHERE a.g IN (SELECT c.g FROM ls_c c LEFT JOIN LATERAL (SELECT DISTINCT b.id, length(c.x) AS l FROM ls_t b WHERE a.x >= a.x) d ON true WHERE c.id > a.id); }

permutation prune column plain gate
