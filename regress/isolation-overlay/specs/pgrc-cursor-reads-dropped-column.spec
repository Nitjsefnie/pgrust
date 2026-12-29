# A cursor over a column-store table, opened and not yet read, whose columns its own transaction then drops with their
# types: it returns their values and its conditions on them hold, as in PostgreSQL (NULLs and no rows before).

setup { CREATE DOMAIN pcd_i AS int; CREATE DOMAIN pcd_t AS text; CREATE TABLE pcd (a int, b pcd_i, c pcd_t) USING pgrcolumnar; }
setup { INSERT INTO pcd SELECT i, i * 10, 'v' || i FROM generate_series(1, 2000) i; CREATE INDEX ON pcd (a); }
setup { VACUUM pcd; }
setup { ANALYZE pcd; }
teardown { DROP TABLE pcd; DROP DOMAIN IF EXISTS pcd_i, pcd_t; }

session s1
setup          { BEGIN; }
step declare   { DECLARE c CURSOR FOR SELECT a, b + 0 AS b, c || '' AS c FROM pcd WHERE b > 19970; }
step byindex   { SET LOCAL enable_seqscan = off; DECLARE c CURSOR FOR SELECT a, b + 0 AS b, c || '' AS c FROM pcd WHERE a BETWEEN 7 AND 9 AND b > 70; }
step total     { DECLARE c CURSOR FOR SELECT count(*), sum(b), max(c) FROM pcd; }
step drop      { DROP DOMAIN pcd_i, pcd_t CASCADE; }
step fetch     { FETCH ALL FROM c; }
step after     { SELECT * FROM pcd WHERE a < 3; }
teardown       { ROLLBACK; }

permutation declare drop fetch after
permutation byindex drop fetch
permutation total drop fetch
