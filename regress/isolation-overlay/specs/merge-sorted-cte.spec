# A sorted CTE merged with other sorted rows: every row of the CTE is there, whether its plan ends in a projection, a sort or a DISTINCT.

setup
{
 CREATE TABLE mc_b (id int, g int);
 INSERT INTO mc_b SELECT i, i % 5 FROM generate_series(1, 40) i;
 CREATE TABLE mc_t (id int);
 INSERT INTO mc_t SELECT i FROM generate_series(1, 6) i;
}
setup		{ ANALYZE mc_b; ANALYZE mc_t; }

teardown	{ DROP TABLE mc_b, mc_t; }

session s1
step distinct	{ WITH a AS MATERIALIZED (SELECT DISTINCT id FROM mc_b ORDER BY id) SELECT count(*), sum(id) FROM (SELECT id FROM a UNION ALL SELECT id FROM mc_t WHERE id < 4 ORDER BY 1 LIMIT 1000) z; }
step rows	{ WITH a AS MATERIALIZED (SELECT DISTINCT id FROM mc_b ORDER BY id) SELECT id FROM a UNION ALL SELECT id FROM mc_t WHERE id < 4 ORDER BY 1 LIMIT 9; }
step last	{ WITH a AS MATERIALIZED (SELECT DISTINCT id FROM mc_b ORDER BY id) SELECT id FROM mc_t WHERE id < 4 UNION ALL SELECT id FROM a ORDER BY 1 LIMIT 9; }
step notin	{ WITH a AS MATERIALIZED (SELECT DISTINCT id FROM mc_b WHERE id < 5 ORDER BY id), c AS (SELECT id FROM a UNION ALL SELECT id FROM mc_t WHERE id < 2 ORDER BY 1 LIMIT 1000) SELECT id FROM mc_t WHERE id NOT IN (SELECT id FROM c) ORDER BY 1; }
step sorted	{ WITH a AS MATERIALIZED (SELECT id FROM mc_b ORDER BY id) SELECT id FROM a UNION ALL SELECT id FROM mc_t WHERE id < 4 ORDER BY 1 LIMIT 9; }
step descending	{ WITH a AS MATERIALIZED (SELECT DISTINCT id FROM mc_b ORDER BY id DESC) SELECT id FROM a UNION ALL SELECT id FROM mc_t WHERE id < 4 ORDER BY 1 DESC LIMIT 4; }
step grouped	{ WITH a AS MATERIALIZED (SELECT g, count(*) AS n FROM mc_b GROUP BY g ORDER BY g) SELECT g, n FROM a UNION ALL SELECT id, 0 FROM mc_t WHERE id < 4 ORDER BY 1, 2 LIMIT 9; }

permutation distinct rows last notin sorted descending grouped
