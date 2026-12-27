# A subplan copied for each partition of a table holds a copy of its InitPlan as well: the first copy runs, whose inner scans run
# again for each row of its outer.

setup		{ CREATE TABLE ic_h (id int, g int) PARTITION BY HASH (id); CREATE TABLE ic_h0 PARTITION OF ic_h FOR VALUES WITH (MODULUS 2, REMAINDER 0); CREATE TABLE ic_h1 PARTITION OF ic_h FOR VALUES WITH (MODULUS 2, REMAINDER 1); }
setup		{ CREATE TABLE ic_p (id int PRIMARY KEY, g int) PARTITION BY RANGE (id); CREATE TABLE ic_p0 PARTITION OF ic_p FOR VALUES FROM (0) TO (10); CREATE TABLE ic_p1 PARTITION OF ic_p FOR VALUES FROM (10) TO (100); }
setup		{ INSERT INTO ic_h SELECT i, i % 4 FROM generate_series(1, 30) i; INSERT INTO ic_p SELECT i, i % 4 FROM generate_series(1, 20) i; CREATE TABLE ic_t (id int, g int); INSERT INTO ic_t SELECT i, i % 4 FROM generate_series(1, 20) i; }
setup		{ ANALYZE ic_h; ANALYZE ic_p; ANALYZE ic_t; }

teardown	{ DROP TABLE ic_h, ic_p, ic_t; }

session s1
setup		{ SET enable_seqscan = off; SET enable_hashjoin = off; SET enable_mergejoin = off; }
step setop	{ SELECT k FROM (VALUES (2), (30)) o (k) WHERE EXISTS (SELECT id, g FROM ic_t WHERE id < k INTERSECT SELECT id, g FROM ic_h WHERE g NOT IN (SELECT (SELECT min(p.id) FROM ic_p p JOIN ic_t t ON p.id = t.id))); }
step plain	{ SELECT count(*), sum(id) FROM ic_h WHERE g NOT IN (SELECT (SELECT min(p.id) FROM ic_p p JOIN ic_t t ON p.id = t.id)); }

permutation setop plain
