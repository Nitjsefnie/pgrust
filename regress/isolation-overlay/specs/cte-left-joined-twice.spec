# A left join above a hash join that keeps its build side's rows (Hash Right, Full or Right Semi Join) finds its matches, for the rows
# that join below it and for those that do not.

setup
{
 CREATE TABLE cj_t (id int, g int, x text);
 INSERT INTO cj_t SELECT i, i % 5, 'x' || i FROM generate_series(1, 30) i;
}
setup		{ ANALYZE cj_t; }

teardown	{ DROP TABLE cj_t; }

session s1
setup		{ SET statement_timeout = '20s'; }
step right	{ WITH w AS (SELECT id, g FROM cj_t LIMIT 7) SELECT p.id, q.id, r.id FROM w p LEFT JOIN w q ON p.g = q.g LEFT JOIN cj_t r ON r.id = p.id ORDER BY 1, 2; }
step unmatched	{ WITH w AS (SELECT id, g FROM cj_t LIMIT 7) SELECT p.id, q.id, r.id FROM w p LEFT JOIN w q ON p.g = q.g LEFT JOIN cj_t r ON r.id = p.id + 26 ORDER BY 1, 2; }
step full	{ WITH w AS (SELECT id, g FROM cj_t LIMIT 7) SELECT count(p.id), count(q.id), count(r.id), count(*) FROM w p FULL JOIN cj_t r ON r.id = p.id LEFT JOIN w q ON p.g = q.g; }
step semi	{ WITH w AS (SELECT id, g FROM cj_t LIMIT 7) SELECT p.id, q.id FROM (SELECT w.* FROM w WHERE EXISTS (SELECT FROM cj_t r WHERE r.id = w.id)) p LEFT JOIN w q ON p.g = q.g ORDER BY 1, 2; }
step sink	{ WITH w AS MATERIALIZED ((SELECT DISTINCT id, x, g FROM cj_t WHERE id < 6) UNION (SELECT id, x, g FROM cj_t WHERE id < 9)) SELECT count(*), count(q.id), count(r.id) FROM (SELECT id, x, g FROM cj_t WHERE id < 9) p LEFT JOIN w q ON p.g = q.g AND q.id < 5 LEFT JOIN w r ON r.id = p.id; }

permutation right
permutation unmatched
permutation full
permutation semi
permutation sink
