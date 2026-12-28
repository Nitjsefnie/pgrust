# A data-modifying WITH query writes every partition and every part of its source, also where its reader reads nothing.

setup
{
 CREATE TABLE cw_p (id int) PARTITION BY RANGE (id);
 CREATE TABLE cw_p1 PARTITION OF cw_p FOR VALUES FROM (0) TO (10);
 CREATE TABLE cw_p2 PARTITION OF cw_p FOR VALUES FROM (10) TO (20);
 CREATE TABLE cw_p3 PARTITION OF cw_p FOR VALUES FROM (20) TO (100);
 INSERT INTO cw_p SELECT generate_series(1, 29, 7);
 CREATE TABLE cw_o (id int);
 INSERT INTO cw_o VALUES (1), (2);
 CREATE TABLE cw_t (id int);
}

teardown	{ DROP TABLE cw_p, cw_o, cw_t; }

session s1
step delete	{ WITH d AS (DELETE FROM cw_p RETURNING id) SELECT * FROM d LIMIT 0; }
step gated	{ WITH d AS (DELETE FROM cw_p RETURNING id) SELECT id FROM d WHERE (SELECT false); }
step update	{ WITH d AS (UPDATE cw_p SET id = id + 1 RETURNING id) SELECT count(*) FROM d WHERE (SELECT false); }
step insert	{ WITH d AS (INSERT INTO cw_t SELECT id + 10 FROM cw_o UNION ALL SELECT id + 20 FROM cw_o RETURNING id) SELECT id FROM d LIMIT 0; }
step see	{ SELECT 'p' AS rel, id FROM cw_p UNION ALL SELECT 't', id FROM cw_t ORDER BY 1, 2; }

permutation delete see
permutation gated see
permutation update see
permutation insert see
