# A correlated subquery inside a scalar subquery, a hashed NOT IN set or a CTE runs once per row of its outer query and never ahead of the
# first one: its outer columns have no value then, so a text one ended the server and 1/id divided by zero.

setup
{
 CREATE TABLE ic_t (id int, x text);
 INSERT INTO ic_t SELECT i, 'x' || i % 9 FROM generate_series(1, 20) i;
 CREATE TABLE ic_o (id int, y text);
 INSERT INTO ic_o VALUES (1, 'x1'), (3, 'x3');
}
setup		{ ANALYZE ic_t; ANALYZE ic_o; }

teardown	{ DROP TABLE ic_t, ic_o; }

session s1
step initplan	{ SELECT (SELECT count(*) FROM ic_t b WHERE b.x = (SELECT max(y) FROM ic_o WHERE y <= b.x)) AS n; }
step function	{ SELECT (SELECT count(*) FROM ic_t b WHERE b.id = (SELECT max(id) FROM ic_o WHERE id < length(b.x))) AS n; }
step raises	{ SELECT (SELECT count(*) FROM ic_t b WHERE b.id = (SELECT max(3 * b.id / b.id + 0 * o.id) FROM ic_o o WHERE o.id >= b.id)) AS n; }
step notin	{ SELECT count(*) FROM ic_t c WHERE c.x NOT IN (SELECT b.x FROM ic_t b WHERE b.x = (SELECT max(y) FROM ic_o WHERE y >= b.x)); }
step notin_raises	{ SELECT count(*) FROM ic_t c WHERE c.id NOT IN (SELECT b.id FROM ic_t b WHERE b.id = (SELECT max(3 * b.id / b.id + 0 * o.id) FROM ic_o o WHERE o.id >= b.id)); }
step window	{ SELECT (SELECT string_agg(id::text, ',' ORDER BY id) FROM (SELECT id, row_number() OVER (ORDER BY id) FROM ic_t b WHERE b.x = (SELECT max(y) FROM ic_o WHERE y <= b.x)) q) AS ids; }
step again	{ SELECT c.id, (SELECT string_agg(coalesce((SELECT max(y) FROM ic_o WHERE y <= b.x), '-'), ',' ORDER BY b.id) FROM ic_t b WHERE b.id < c.id) AS ys FROM ic_t c WHERE c.id < 6 ORDER BY 1; }

permutation initplan function raises notin notin_raises window again
