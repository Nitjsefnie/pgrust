# A subquery of an outer row that holds a CTE, planned once into each partition of the outer table: every row reads the CTE's rows of its own
# run, not those of the rows before it as well.

setup
{
 CREATE TABLE ia_t (id int);
 INSERT INTO ia_t VALUES (1), (2), (15);
 CREATE TABLE ia_p (id int, owner text) PARTITION BY RANGE (id);
 CREATE TABLE ia_p1 PARTITION OF ia_p FOR VALUES FROM (0) TO (10);
 CREATE TABLE ia_p2 PARTITION OF ia_p FOR VALUES FROM (10) TO (100);
 INSERT INTO ia_p SELECT i, CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END FROM unnest(ARRAY[1, 2, 3, 4, 15, 16, 17]) i;
 CREATE ROLE regress_ia_reader;
 GRANT SELECT ON ia_t, ia_p TO regress_ia_reader;
 ALTER TABLE ia_p ENABLE ROW LEVEL SECURITY;
 CREATE POLICY p ON ia_p USING ((SELECT count(*) FROM ia_t t WHERE t.id < 3 * (WITH c AS MATERIALIZED (SELECT ia_p.owner o) SELECT count(*) FROM c WHERE o = 'x')) > 0);
}
setup		{ ANALYZE ia_t; ANALYZE ia_p; }

teardown	{ DROP TABLE ia_p, ia_t; DROP ROLE regress_ia_reader; }

session s1
step count	{ SELECT a.id, (SELECT max(b.id + (WITH c AS MATERIALIZED (SELECT a.id a) SELECT count(*) FROM c)) FROM ia_t b) AS m FROM ia_p a ORDER BY 1; }
step value	{ SELECT a.id, (SELECT count(*) FROM ia_t b WHERE b.id = (WITH c AS MATERIALIZED (SELECT a.id a) SELECT a FROM c)) AS n FROM ia_p a ORDER BY 1; }
step twice	{ SELECT a.id, (SELECT max(b.id + (WITH c AS (SELECT a.id a) SELECT count(*) FROM c x, c y)) FROM ia_t b) AS m FROM ia_p a ORDER BY 1; }
step union	{ SELECT a.id, (SELECT max(b.id + (WITH c AS MATERIALIZED (SELECT a.id a) SELECT sum(c.a) FROM c)) FROM ia_t b) AS m FROM (SELECT id FROM ia_p UNION ALL SELECT id + 50 FROM ia_p) a ORDER BY 1; }
step policy	{ SET ROLE regress_ia_reader; SELECT id, owner FROM ia_p ORDER BY 1; RESET ROLE; }

permutation count value twice union policy
