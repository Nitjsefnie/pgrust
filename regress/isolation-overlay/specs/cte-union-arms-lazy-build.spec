# The arms of a UNION ALL probe one hash table that is made from a WITH query the first arm reads too: an arm without a row leaves
# the table to the next one, and the WITH query's rows are still there.

setup
{
 CREATE TABLE cua_t (id int, x text);
 INSERT INTO cua_t SELECT i, 'x' || i FROM generate_series(1, 30) i;
 CREATE TABLE cua_i (id int, g int);
 INSERT INTO cua_i SELECT i, i % 7 FROM generate_series(1, 200) i;
}
setup		{ ANALYZE cua_t, cua_i; }
teardown	{ DROP TABLE cua_t, cua_i; }

session s1
step except	{ WITH w0 AS MATERIALIZED (SELECT id, x FROM cua_t), w2 AS (SELECT a.id FROM w0 a JOIN w0 b ON a.id = b.id EXCEPT SELECT id FROM w0), w3 AS (SELECT id FROM w2 UNION ALL SELECT id FROM cua_i) SELECT count(*) FROM w3 p JOIN w2 q ON p.id = q.id; }
step rows	{ WITH w0 AS MATERIALIZED (SELECT id, x FROM cua_t), w2 AS (SELECT a.id FROM w0 a JOIN w0 b ON a.id = b.id EXCEPT SELECT id FROM w0 WHERE id > 3), w3 AS (SELECT id FROM w2 WHERE id > 9 UNION ALL SELECT id FROM cua_i) SELECT count(*), sum(p.id) FROM w3 p JOIN w2 q ON p.id = q.id; }
step join	{ WITH w0 AS MATERIALIZED (SELECT id, x FROM cua_t), w2 AS (SELECT a.id FROM w0 a JOIN w0 b ON a.id = b.id EXCEPT SELECT id FROM w0 WHERE id > 3), w3 AS (SELECT id FROM w2 WHERE id > 9 UNION ALL SELECT i.id FROM cua_i i JOIN cua_t t ON t.id = i.g) SELECT count(*), sum(p.id) FROM w3 p JOIN w2 q ON p.id = q.id; }

permutation except rows join
