# A one-time filter of a correlated subquery that asks a hashed subquery, a CTE or a scalar subquery of its own: each is made again for
# each outer row before the filter is checked, also when the row before did not pass and the rest of the subquery never ran.

setup
{
 CREATE TABLE gr_t (id int, x text);
 INSERT INTO gr_t SELECT i, 'x' || i FROM generate_series(1, 9) i;
 CREATE TABLE gr_o (id int);
 INSERT INTO gr_o SELECT generate_series(1, 4);
}
setup		{ ANALYZE gr_t; ANALYZE gr_o; }

teardown	{ DROP TABLE gr_t, gr_o; }

session s1
setup		{ SET statement_timeout = '20s'; }
step raising	{ SELECT t.id, EXISTS (SELECT FROM gr_o WHERE t.id IN (SELECT 12 / (12 / t.id)) OFFSET 0) FROM gr_t t ORDER BY 1; }
step notin	{ SELECT t.id, EXISTS (SELECT FROM gr_o WHERE t.id NOT IN (SELECT 12 / (12 / t.id)) OFFSET 0) FROM gr_t t ORDER BY 1; }
step quiet	{ SELECT t.id, EXISTS (SELECT FROM gr_o WHERE t.id IN (SELECT CASE WHEN t.id IN (2, 5, 6) THEN t.id END) OFFSET 0) FROM gr_t t ORDER BY 1; }
step text	{ SELECT t.id, EXISTS (SELECT FROM gr_o WHERE t.x NOT IN (SELECT 'x' || 12 / (12 / t.id)) OFFSET 0) FROM gr_t t ORDER BY 1; }
step two	{ SELECT t.id, EXISTS (SELECT FROM gr_o WHERE (t.id, t.x) IN (SELECT 12 / (12 / t.id), t.x) OFFSET 0) FROM gr_t t ORDER BY 1; }
step lateral	{ SELECT t.id, l.id FROM gr_t t CROSS JOIN LATERAL (SELECT o.id FROM gr_o o WHERE t.id IN (SELECT 36 / t.id) OFFSET 0) l ORDER BY 1, 2; }
step nested	{ SELECT t.id, EXISTS (SELECT FROM gr_o a JOIN gr_o b ON a.id = b.id WHERE t.id IN (SELECT CASE WHEN o.id < 3 THEN 2 * o.id END FROM gr_o o WHERE o.id < t.id) OFFSET 0) FROM gr_t t ORDER BY 1; }
step cte	{ SELECT t.id, EXISTS (WITH w AS MATERIALIZED (SELECT t.id % 4 * 2 AS v FROM gr_o LIMIT 3) SELECT FROM gr_o WHERE t.id IN (SELECT v FROM w) OFFSET 0) FROM gr_t t ORDER BY 1; }
step scalar	{ SELECT t.id, EXISTS (WITH w AS MATERIALIZED (SELECT t.id % 4 * 2 AS v FROM gr_o LIMIT 3) SELECT FROM gr_o WHERE t.id = (SELECT max(v) FROM w) OFFSET 0) FROM gr_t t ORDER BY 1; }
step both	{ SELECT t.id, EXISTS (SELECT FROM gr_o WHERE t.id IN (SELECT 12 / (12 / t.id)) AND t.id < (SELECT max(o.id) + t.id % 3 FROM gr_o o) OFFSET 0) FROM gr_t t ORDER BY 1; }

permutation raising
permutation notin
permutation quiet
permutation text
permutation two
permutation lateral
permutation nested
permutation cte
permutation scalar
permutation both
