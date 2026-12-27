# A nested loop over a grouped subquery, whose own rows ask a correlated subquery that sorts or groups: the groups are made once and kept
# across the outer rows, what the correlated subquery reads runs again for each of its rows.

setup
{
 CREATE TABLE kg_i (id int PRIMARY KEY, g int);
 INSERT INTO kg_i SELECT i, i * 7 % 10 FROM generate_series(1, 40) i;
 CREATE TABLE kg_t (id int, x text, g int);
 INSERT INTO kg_t SELECT i, 'x' || i % 7, i % 10 FROM generate_series(1, 30) i;
}
setup		{ ANALYZE kg_i; ANALYZE kg_t; }

teardown	{ DROP TABLE kg_i, kg_t; }

session s1
step sort	{ SELECT (SELECT count(*) || ':' || sum(r.g) FROM (SELECT 'x3'::text x OFFSET 0) o JOIN (SELECT g, max(x) x FROM kg_t t WHERE g >= (SELECT i.g FROM kg_i i WHERE i.id BETWEEN t.id AND t.id + 1 ORDER BY i.g DESC LIMIT 1) GROUP BY g) r ON r.x >= o.x); }
step groups	{ SELECT count(*), sum(r.g) FROM (SELECT 'x3'::text x OFFSET 0) o JOIN (SELECT g, max(x) x FROM kg_t t WHERE g >= (SELECT max(i.g) FROM kg_i i WHERE i.id BETWEEN t.id AND t.id + 1) GROUP BY g) r ON r.x >= o.x; }
step again	{ SET enable_material = off; SET enable_hashjoin = off; SET enable_mergejoin = off; SELECT o.id, count(*), sum(r.g) FROM kg_t o JOIN (SELECT g, max(x) x FROM kg_t t WHERE g >= (SELECT i.g FROM kg_i i WHERE i.id BETWEEN t.id AND t.id + 1 ORDER BY i.g DESC LIMIT 1) GROUP BY g) r ON r.x > o.x WHERE o.id < 6 GROUP BY o.id ORDER BY o.id; }

permutation sort groups again
