# A hash join whose build comes out empty skips what feeds its outer side alone. The runner's skip holds the first pipelines of a program, so in
# a longer one a hashed subquery was skipped and the scan that asks it was not: "the LAZY set's build ran without sealing it".

setup
{
 CREATE TABLE sf_p (id int, x text, n numeric(10,2), g int) PARTITION BY RANGE (id);
 CREATE TABLE sf_p1 PARTITION OF sf_p FOR VALUES FROM (1) TO (7);
 CREATE TABLE sf_p2 PARTITION OF sf_p FOR VALUES FROM (7) TO (14);
 CREATE TABLE sf_p3 PARTITION OF sf_p FOR VALUES FROM (14) TO (30);
 CREATE TABLE sf_p4 PARTITION OF sf_p DEFAULT;
 INSERT INTO sf_p SELECT i, 'x' || i % 9, i * 1.5, i % 4 + 1 FROM generate_series(1, 20) i;
 INSERT INTO sf_p VALUES (NULL, 'nn', 7, 2);
 CREATE INDEX ON sf_p (id);
 CREATE TABLE sf_l (id int, x text, n numeric(10,2), g int) PARTITION BY LIST (g);
 CREATE TABLE sf_l1 PARTITION OF sf_l FOR VALUES IN (1);
 CREATE TABLE sf_l2 PARTITION OF sf_l FOR VALUES IN (2, 3);
 CREATE TABLE sf_l3 PARTITION OF sf_l FOR VALUES IN (NULL, 4);
 CREATE TABLE sf_l4 PARTITION OF sf_l FOR VALUES IN (9);
 INSERT INTO sf_l SELECT i, 'x' || i % 9, i * 1.5, i % 4 + 1 FROM generate_series(1, 20) i WHERE i % 3 <> 0;
 CREATE INDEX ON sf_l (id);
 CREATE TABLE sf_c (id int, x text, n numeric(10,2), g int) PARTITION BY RANGE (id);
 CREATE TABLE sf_c1 PARTITION OF sf_c FOR VALUES FROM (1) TO (10);
 CREATE TABLE sf_c2 PARTITION OF sf_c FOR VALUES FROM (10) TO (20);
 CREATE TABLE sf_c3 PARTITION OF sf_c FOR VALUES FROM (20) TO (30);
 INSERT INTO sf_c VALUES (1, 'x5', 50, 30), (12, 'x4', 40, 2);
}
setup		{ ANALYZE sf_p; ANALYZE sf_l; ANALYZE sf_c; }

teardown	{ DROP TABLE sf_p, sf_l, sf_c; }

session s1
step empty	{ WITH w AS MATERIALIZED (SELECT id FROM sf_p WHERE id NOT IN (SELECT max(id) FROM sf_p WHERE id >= (SELECT count(g) FROM sf_p WHERE id >= (SELECT 1))) AND id IN (SELECT id FROM sf_l WHERE id >= 25)) SELECT id FROM w WHERE id <= (SELECT g FROM sf_c WHERE id = (SELECT 1)); }
step rows	{ WITH w AS MATERIALIZED (SELECT id FROM sf_p WHERE id NOT IN (SELECT max(id) FROM sf_p WHERE id >= (SELECT count(g) FROM sf_p WHERE id >= (SELECT 1))) AND id IN (SELECT id FROM sf_l WHERE id >= 17)) SELECT id FROM w WHERE id <= (SELECT g FROM sf_c WHERE id = (SELECT 1)) ORDER BY id; }

permutation empty rows
