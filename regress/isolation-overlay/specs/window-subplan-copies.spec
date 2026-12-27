# A hashed subplan that filters each partition of a table is copied for every partition: a window it reads is an object of each copy.

setup		{ CREATE TABLE ws_h (id int, g int) PARTITION BY HASH (id); CREATE TABLE ws_h0 PARTITION OF ws_h FOR VALUES WITH (MODULUS 3, REMAINDER 0); CREATE TABLE ws_h1 PARTITION OF ws_h FOR VALUES WITH (MODULUS 3, REMAINDER 1); CREATE TABLE ws_h2 PARTITION OF ws_h FOR VALUES WITH (MODULUS 3, REMAINDER 2); }
setup		{ INSERT INTO ws_h SELECT i, i % 4 FROM generate_series(1, 30) i; CREATE TABLE ws_t (id int, g int); INSERT INTO ws_t SELECT i, i % 4 FROM generate_series(1, 20) i; }
setup		{ ANALYZE ws_h; ANALYZE ws_t; }

teardown	{ DROP TABLE ws_h, ws_t; }

session s1
step setop	{ SELECT count(*), sum(id) FROM ws_h WHERE id NOT IN (SELECT sum(id) OVER (PARTITION BY g ORDER BY id) FROM ws_t UNION SELECT id FROM ws_t WHERE id < 4); }
step distinct	{ SELECT count(*), sum(id) FROM ws_h WHERE id NOT IN (SELECT DISTINCT sum(id) OVER (PARTITION BY g ORDER BY id) FROM ws_t); }
step join	{ SELECT count(*), sum(id) FROM ws_h WHERE id NOT IN (SELECT a.s FROM (SELECT id, sum(id) OVER (PARTITION BY g ORDER BY id) AS s FROM ws_t) a JOIN (SELECT id, sum(g) OVER (PARTITION BY g ORDER BY id) AS s FROM ws_t) b ON a.id = b.id); }
step pulled	{ SELECT count(*), sum(id) FROM ws_h WHERE id IN (SELECT count(*) OVER () - id FROM ws_t); }

permutation setop distinct join pulled
