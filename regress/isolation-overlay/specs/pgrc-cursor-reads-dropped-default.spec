# A cursor over a column-store table, opened and not yet read, whose transaction then drops a column added with a default
# after the table's rows: those rows return the default, as in PostgreSQL (NULL or an error before). A heap table read
# by its index gave NULL too.

setup { CREATE DOMAIN pcf_i AS int; CREATE DOMAIN pcf_t AS text; CREATE TABLE pcf (a int) USING pgrcolumnar; }
setup { INSERT INTO pcf SELECT i FROM generate_series(1, 2000) i; CREATE INDEX ON pcf (a); }
setup { VACUUM pcf; }
setup { ALTER TABLE pcf ADD COLUMN b pcf_i DEFAULT 7, ADD COLUMN c pcf_t DEFAULT 'a default of many bytes', ADD COLUMN d pcf_i; }
setup { CREATE TABLE pcfh (a int PRIMARY KEY); INSERT INTO pcfh SELECT i FROM generate_series(1, 2000) i; }
setup { ALTER TABLE pcfh ADD COLUMN b pcf_i DEFAULT 7, ADD COLUMN c pcf_t DEFAULT 'a default of many bytes'; }
teardown { DROP TABLE pcf, pcfh; DROP DOMAIN IF EXISTS pcf_i, pcf_t; }

session s1
setup          { BEGIN; }
step newer     { INSERT INTO pcf VALUES (2001, 8, 'own'), (2002, NULL, NULL); }
step declare   { DECLARE c CURSOR FOR SELECT a, b + 0 AS b, c || '' AS c FROM pcf WHERE a IN (1, 2, 2001, 2002); }
step byindex   { SET LOCAL enable_seqscan = off; DECLARE c CURSOR FOR SELECT a, b + 0 AS b, c || '' AS c FROM pcf WHERE a BETWEEN 1999 AND 2002; }
step heap      { SET LOCAL enable_seqscan = off; DECLARE c CURSOR FOR SELECT a, b + 0 AS b, c || '' AS c FROM pcfh WHERE a < 3; }
step total     { DECLARE c CURSOR FOR SELECT count(*), sum(b), min(c), count(d) FROM pcf WHERE b = 7; }
step drop      { DROP DOMAIN pcf_i, pcf_t CASCADE; }
step fetch     { FETCH ALL FROM c; }
step after     { SELECT * FROM pcf WHERE a < 3; }
teardown       { ROLLBACK; }

permutation declare drop fetch after
permutation newer declare drop fetch
permutation byindex drop fetch
permutation newer byindex drop fetch
permutation newer total drop fetch
permutation total drop fetch
permutation heap drop fetch
