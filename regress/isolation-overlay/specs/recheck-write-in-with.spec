# A write inside a WITH judged again after a wait: the subqueries over a partitioned
# table inside another subquery are read again, from their first partition's rows.

setup
{
 CREATE TABLE rww_t (id int, v int);
 INSERT INTO rww_t VALUES (1, 0), (2, 0);
 CREATE TABLE rww_q (id int, g int) PARTITION BY RANGE (id);
 CREATE TABLE rww_q0 PARTITION OF rww_q FOR VALUES FROM (-5) TO (0);
 CREATE TABLE rww_q1 PARTITION OF rww_q FOR VALUES FROM (0) TO (10);
 CREATE TABLE rww_q2 PARTITION OF rww_q FOR VALUES FROM (10) TO (20);
 INSERT INTO rww_q SELECT i, i % 3 FROM generate_series(0, 19) i;
 ANALYZE rww_t, rww_q;
}
teardown { DROP TABLE rww_t, rww_q; }

session s1
setup { BEGIN; }
step chg { UPDATE rww_t SET v = 5 WHERE id = 1; }
step c { COMMIT; }

session s2
step nest { WITH u AS (UPDATE rww_t SET v = v + 10 * (EXISTS (SELECT FROM rww_q WHERE id = (SELECT id FROM rww_q WHERE g = 2 LIMIT 1)))::int WHERE id = 1 RETURNING *) SELECT * FROM u; }
step value { WITH u AS (UPDATE rww_t SET v = v + (SELECT id FROM rww_q WHERE id > (SELECT id FROM rww_q WHERE g = 2 OFFSET 2 LIMIT 1) LIMIT 1) WHERE id = 1 RETURNING *) SELECT * FROM u; }
step list { WITH u AS (UPDATE rww_t SET v = v + cardinality(ARRAY(SELECT id FROM rww_q WHERE id > (SELECT id FROM rww_q OFFSET 3 LIMIT 1) LIMIT 9)) WHERE id = 1 RETURNING *) SELECT * FROM u; }
step mrg { WITH u AS (MERGE INTO rww_t t USING (VALUES (1)) s (id) ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = t.v + (SELECT id FROM rww_q WHERE id > (SELECT id FROM rww_q WHERE g = 2 LIMIT 1) LIMIT 1) RETURNING t.*) SELECT * FROM u; }
step two { WITH u AS (UPDATE rww_t SET v = v + (SELECT id FROM rww_q WHERE id > (SELECT id FROM rww_q WHERE g = 2 LIMIT 1) LIMIT 1) WHERE id = 1 RETURNING *), w AS (UPDATE rww_t SET v = v + 1 WHERE id = 2 RETURNING *) SELECT * FROM u UNION ALL SELECT * FROM w; }
step sel { SELECT * FROM rww_t ORDER BY id; }

permutation chg nest c sel
permutation chg value c sel
permutation chg list c sel
permutation chg mrg c sel
permutation chg two c sel
