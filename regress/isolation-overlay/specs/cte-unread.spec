# A CTE whose one reader is a CTE that nothing reads: PostgreSQL never runs it, so what its sort or DISTINCT would raise is not raised.

setup		{ CREATE TABLE cu_t (id int, g int); INSERT INTO cu_t SELECT i, i % 4 FROM generate_series(1, 20) i; }
setup		{ ANALYZE cu_t; }

teardown	{ DROP TABLE cu_t; }

session s1
step sort	{ WITH a AS MATERIALIZED (SELECT 1 / (id - 5) AS v FROM cu_t ORDER BY 1), b AS (SELECT * FROM a) SELECT count(*) FROM cu_t; }
step distinct	{ WITH a AS MATERIALIZED (SELECT DISTINCT 1 / (id - 5) AS v FROM cu_t), b AS (SELECT * FROM a) SELECT count(*) FROM cu_t; }
step union	{ WITH a AS MATERIALIZED (SELECT 1 / (id - 5) AS v FROM cu_t UNION SELECT id FROM cu_t), b AS (SELECT * FROM a) SELECT count(*) FROM cu_t; }
step merge	{ SET enable_hashagg = off; WITH a AS MATERIALIZED (SELECT id, g FROM cu_t UNION SELECT g, id FROM cu_t), b AS (SELECT * FROM a) SELECT count(*), sum(id) FROM cu_t; RESET enable_hashagg; }
step read	{ WITH a AS MATERIALIZED (SELECT DISTINCT 1 / (id - 5) AS v FROM cu_t), b AS (SELECT * FROM a) SELECT count(*) FROM b; }

permutation sort distinct union merge read
