# A partitioned inner side whose partitions are chosen by a correlated subquery, for each outer row: the choice compiled the subquery where
# none can run, and the session ended.

setup
{
 CREATE TABLE ps_p (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE ps_p1 PARTITION OF ps_p FOR VALUES FROM (0) TO (100);
 CREATE TABLE ps_p2 PARTITION OF ps_p FOR VALUES FROM (100) TO (200);
 CREATE TABLE ps_p3 PARTITION OF ps_p FOR VALUES FROM (200) TO (300);
 INSERT INTO ps_p SELECT i, i % 7 FROM generate_series(1, 299) i;
 CREATE INDEX ON ps_p (id);
 CREATE FUNCTION ps_f(x int) RETURNS int LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN x * 10; END $$;
 CREATE TABLE ps_o (id int);
 INSERT INTO ps_o VALUES (3), (150), (299), (400), (NULL);
}
setup		{ ANALYZE ps_p; ANALYZE ps_o; }

teardown	{ DROP TABLE ps_p, ps_o; DROP FUNCTION ps_f(int); }

session s1
setup		{ SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_seqscan = off; }
step inlist	{ SELECT a.id, b.id AS bi, b.g FROM ps_o a LEFT JOIN ps_p b ON b.id = a.id AND b.id IN ((SELECT 4), ps_f(4), (SELECT a.id)) ORDER BY 1; }
step range	{ SELECT a.id, (SELECT count(*) FROM ps_p b WHERE b.id > (SELECT a.id)) AS n FROM ps_o a ORDER BY 1; }
step nested	{ SELECT a.id, count(*) FROM ps_o a, ps_p b, ps_p c WHERE b.id = a.id AND c.g = b.g AND c.id <= (SELECT a.id) GROUP BY 1 ORDER BY 1; }
step semi	{ SELECT a.id FROM ps_o a WHERE EXISTS (SELECT 1 FROM ps_p b WHERE b.id = a.id AND b.id <= (SELECT a.id)) ORDER BY 1; }
step hashed	{ SET enable_seqscan = on; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off; SELECT a.id, (SELECT count(*) FROM ps_p b WHERE b.id = CASE WHEN a.id IN (SELECT o.id FROM ps_o o WHERE o.id < 200) THEN a.id ELSE 4 END) AS n FROM ps_o a ORDER BY 1; }

permutation inlist range nested semi hashed
