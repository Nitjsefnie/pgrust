# A write skew under SERIALIZABLE where the column table is sealed before and after the other transaction's insert, both
# after the reader's snapshot: the row went into a segment the reader's view never lists, and the part that holds it now
# names the VACUUM alone. PostgreSQL fails the reader; both committed before.

setup
{
 CREATE TABLE st_c (id int, v int) USING pgrcolumnar;
 CREATE TABLE st_d (id int, v int);
 INSERT INTO st_c SELECT g, g FROM generate_series(1, 30) g;
}
teardown { DROP TABLE st_c, st_d; }

session r
step rb   { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT 1 AS one; }
step rw   { INSERT INTO st_d VALUES (1, 1); }
step rs   { SELECT count(*) FROM st_c WHERE id = 900; }
step rc   { COMMIT; }

session w
step wb   { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM st_d; }
step wi   { INSERT INTO st_c VALUES (900, 0); }
step wq   { SELECT count(*) FROM st_c WHERE id = 5; }
step wc   { COMMIT; }

session m
step mv   { VACUUM st_c; }
step mv2  { VACUUM st_c; }
step mc   { SELECT (SELECT count(*) FROM st_c) AS c, (SELECT count(*) FROM st_d) AS d; }

permutation rb mv wb wi wc mv2 rw rs rc mc
permutation rb mv wb wi wc rw rs rc mc
permutation rb mv wb wq wc mv2 rs rc mc
