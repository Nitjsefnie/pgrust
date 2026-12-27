# A subplan run again for each row below the inner side of a merge join, which waits for the outer side's first row.

setup		{ CREATE TABLE rl_t (id int, g int); INSERT INTO rl_t SELECT i, i % 4 FROM generate_series(1, 20) i; }
setup		{ ANALYZE rl_t; }

teardown	{ DROP TABLE rl_t; }

session s1
setup		{ SET enable_hashjoin = off; SET enable_nestloop = off; }
step distinct	{ SELECT count(*), sum(a.id), sum(b.id) FROM rl_t a JOIN (SELECT o.id, o.g FROM rl_t o WHERE o.g <> (SELECT max(g) FROM (SELECT DISTINCT i.g FROM rl_t i WHERE i.id < o.id) q)) b ON a.g = b.g; }
step sorted	{ SELECT count(*), sum(a.id), sum(b.id) FROM rl_t a JOIN (SELECT o.id, o.g FROM rl_t o WHERE o.g < (SELECT sum(id) FROM (SELECT i.id FROM rl_t i WHERE i.id < o.id ORDER BY i.g, i.id LIMIT 3) q)) b ON a.g = b.g; }
step empty	{ SELECT count(*), sum(a.id), sum(b.id) FROM (SELECT * FROM rl_t WHERE id < 0) a JOIN (SELECT o.id, o.g FROM rl_t o WHERE o.g <> (SELECT max(g) FROM (SELECT DISTINCT i.g FROM rl_t i WHERE i.id < o.id) q)) b ON a.g = b.g; }

permutation distinct sorted empty
