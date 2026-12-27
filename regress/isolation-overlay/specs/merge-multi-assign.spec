# A MERGE of several WHEN clauses that each assign several columns from a subquery: each clause gets the values of its own subquery. Plain and
# correlated subqueries, two in one clause, a partitioned target, a view, and a statement kept in a function's body.

setup
{
 CREATE TABLE mm_t (id int, a int, b int, c int, d int);
 INSERT INTO mm_t SELECT i, i, i, i, i FROM generate_series(1, 4) i;
 CREATE TABLE mm_s (id int, k int);
 INSERT INTO mm_s VALUES (1, 1), (2, 2), (3, 1), (4, 3), (5, 1);
 CREATE TABLE mm_p (id int, a int, b int, c int, d int) PARTITION BY RANGE (id);
 CREATE TABLE mm_p1 PARTITION OF mm_p FOR VALUES FROM (1) TO (3);
 CREATE TABLE mm_p2 (d int, c int, b int, a int, id int);
 ALTER TABLE mm_p ATTACH PARTITION mm_p2 FOR VALUES FROM (3) TO (9);
 INSERT INTO mm_p SELECT * FROM mm_t;
 CREATE VIEW mm_v AS SELECT id, a, b FROM mm_t;
 CREATE FUNCTION mm_f() RETURNS void LANGUAGE sql BEGIN ATOMIC
  MERGE INTO mm_t t USING mm_s s ON t.id = s.id
   WHEN MATCHED AND s.k = 1 THEN UPDATE SET (a, b) = (SELECT 10, s.id)
   WHEN MATCHED THEN UPDATE SET (a, b) = (SELECT 20, s.id + 100);
 END;
}

teardown	{ DROP FUNCTION mm_f(); DROP VIEW mm_v; DROP TABLE mm_t, mm_s, mm_p; }

session s1
step begin	{ BEGIN; }
step plain	{ MERGE INTO mm_t t USING mm_s s ON t.id = s.id WHEN MATCHED AND s.k = 1 THEN UPDATE SET (a, b) = (SELECT 10, 11) WHEN MATCHED THEN UPDATE SET (a, b) = (SELECT 20, 21); }
step corr	{ MERGE INTO mm_t t USING mm_s s ON t.id = s.id WHEN MATCHED AND s.k = 1 THEN UPDATE SET (a, b) = (SELECT max(x.id) + 10, t.id FROM mm_s x WHERE x.k = s.k) WHEN MATCHED AND s.k = 2 THEN UPDATE SET (c, d) = (SELECT 20, s.id), a = 7 WHEN MATCHED THEN UPDATE SET (b, c) = (SELECT t.d + 30, 31) WHEN NOT MATCHED THEN INSERT VALUES (s.id, 0, 0, 0, 0); }
step two	{ MERGE INTO mm_t t USING mm_s s ON t.id = s.id WHEN MATCHED AND s.k = 1 THEN UPDATE SET (a, b) = (SELECT 10, s.id), (c, d) = (SELECT 12, 13) WHEN MATCHED THEN UPDATE SET (d, c) = (SELECT 20, 21), (b, a) = (SELECT s.k + 22, 23); }
step part	{ MERGE INTO mm_p t USING mm_s s ON t.id = s.id WHEN MATCHED AND s.k = 1 THEN UPDATE SET (a, b) = (SELECT 10, t.id) WHEN MATCHED THEN UPDATE SET (b, c) = (SELECT 20, s.k); }
step view	{ MERGE INTO mm_v t USING mm_s s ON t.id = s.id WHEN MATCHED AND s.k = 1 THEN UPDATE SET (a, b) = (SELECT 10, t.id) WHEN MATCHED THEN UPDATE SET (b, a) = (SELECT 20, s.k); }
step func	{ SELECT mm_f(); }
step show	{ SELECT * FROM mm_t ORDER BY 1; }
step showp	{ SELECT * FROM mm_p ORDER BY 1; }
step undo	{ ROLLBACK; }

permutation begin plain show undo
permutation begin corr show undo
permutation begin two show undo
permutation begin part showp undo
permutation begin view show undo
permutation begin func show undo
