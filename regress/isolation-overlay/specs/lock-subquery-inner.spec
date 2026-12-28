# A row lock that waited, over a nested loop whose inner side is a subquery kept apart (OFFSET 0, a security barrier view): the row is joined again with the
# subquery's row it had. Below a left join it came with NULLs, below a lateral one not at all.

setup
{
 CREATE TABLE ls_t (id int PRIMARY KEY, g int);
 INSERT INTO ls_t SELECT i, i % 4 FROM generate_series(1, 9) i;
 CREATE TABLE ls_b (lo int, hi int, x text);
 INSERT INTO ls_b SELECT i * 3, i * 3 + 1, 'b' || i FROM generate_series(1, 5) i;
 CREATE VIEW ls_v WITH (security_barrier) AS SELECT * FROM ls_b;
}
teardown	{ DROP TABLE ls_t, ls_b CASCADE; }

session s1
step b1		{ BEGIN; }
step upd	{ UPDATE ls_t SET g = 77 WHERE id > 1; }
step key	{ UPDATE ls_t SET g = g + 100 WHERE id IN (3, 4); }
step c1		{ COMMIT; }

session s2
setup		{ SET enable_hashjoin = off; SET enable_mergejoin = off; }
step left	{ SELECT t.*, q.x FROM ls_t t LEFT JOIN (SELECT lo, hi, x FROM ls_b OFFSET 0) q ON t.id BETWEEN q.lo AND q.hi FOR UPDATE OF t; }
step view	{ SELECT t.*, q.x FROM ls_t t LEFT JOIN ls_v q ON t.id BETWEEN q.lo AND q.hi AND q.x <> 'b2' FOR NO KEY UPDATE OF t; }
step lat	{ SELECT t.*, q.x FROM ls_t t JOIN LATERAL (SELECT x FROM ls_b WHERE t.id BETWEEN lo - 1 AND hi OFFSET 0) q ON true FOR UPDATE OF t; }
step latleft	{ SELECT t.*, q.x FROM ls_t t LEFT JOIN LATERAL (SELECT x, lo + t.g y FROM ls_b WHERE t.id BETWEEN lo AND hi OFFSET 0) q ON q.y < 50 FOR UPDATE OF t; }
step two	{ SELECT t.*, q.x, r.x FROM ls_t t LEFT JOIN (SELECT lo, hi, x FROM ls_b OFFSET 0) q ON t.id BETWEEN q.lo AND q.hi LEFT JOIN (SELECT lo, x FROM ls_b OFFSET 0) r ON r.lo = t.id FOR UPDATE OF t; }

permutation b1 upd left c1
permutation b1 key left c1
permutation b1 upd view c1
permutation b1 upd lat c1
permutation b1 upd latleft c1
permutation b1 upd two c1
