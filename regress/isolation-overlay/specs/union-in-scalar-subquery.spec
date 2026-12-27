# A join inside a scalar subquery whose build side is a UNION ALL of an aggregated part and one over a heap and a column partition: every part's rows are in the
# table, also when the subquery is read once per row of a table it does not depend on.

setup
{
 CREATE TABLE us_o (id int, g int);
 INSERT INTO us_o SELECT i, i % 4 FROM generate_series(1, 40) i;
 CREATE TABLE us_b (id int, g int);
 INSERT INTO us_b SELECT i, i % 4 FROM generate_series(1, 30) i;
 CREATE TABLE us_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE us_p1 PARTITION OF us_p FOR VALUES FROM (0) TO (110) USING pgrcolumnar;
 CREATE TABLE us_p2 PARTITION OF us_p FOR VALUES FROM (110) TO (200);
 INSERT INTO us_p SELECT i, i % 4 FROM generate_series(100, 119) i;
}
setup		{ ANALYZE us_o; ANALYZE us_b; ANALYZE us_p; }

teardown	{ DROP TABLE us_o, us_b, us_p; }

session s1
setup		{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step first	{ SELECT (SELECT count(*) || ':' || sum(u.id) FROM (SELECT x.g FROM us_o x JOIN us_o y ON x.id = y.id) o JOIN (SELECT id, g FROM us_b UNION SELECT id, g FROM us_p UNION ALL SELECT id, g FROM us_p) u ON u.g = o.g) AS v; }
step last	{ SELECT (SELECT count(*) || ':' || sum(u.id) FROM (SELECT x.g FROM us_o x JOIN us_o y ON x.id = y.id) o JOIN (SELECT id, g FROM us_p UNION ALL (SELECT id, g FROM us_b UNION SELECT id, g FROM us_p)) u ON u.g = o.g) AS v; }
step middle	{ SELECT (SELECT count(*) || ':' || sum(u.id) FROM (SELECT x.g FROM us_o x JOIN us_o y ON x.id = y.id) o JOIN (SELECT id, g FROM us_b UNION ALL SELECT DISTINCT id, g FROM us_p UNION ALL SELECT id, g FROM us_p) u ON u.g = o.g) AS v; }
step rows	{ SELECT b.id, (SELECT sum(u.id) FROM (SELECT x.g FROM us_o x JOIN us_o y ON x.id = y.id) o JOIN (SELECT id, g FROM us_b UNION SELECT id, g FROM us_p UNION ALL SELECT id, g FROM us_p) u ON u.g = o.g) AS v FROM us_b b WHERE b.id < 4 ORDER BY 1; }
step cte	{ WITH w AS MATERIALIZED (SELECT u.id FROM (SELECT x.g FROM us_o x JOIN us_o y ON x.id = y.id) o JOIN (SELECT id, g FROM us_b UNION SELECT id, g FROM us_p UNION ALL SELECT id, g FROM us_p) u ON u.g = o.g) SELECT count(*), sum(id), (SELECT max(id) FROM w) AS m FROM w; }

permutation first last middle rows cte
