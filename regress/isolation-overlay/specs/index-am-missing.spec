# An index whose access method the server lacks (a data directory of a PostgreSQL with an extension that is not built
# in), made here by pointing pg_am at a handler that does not exist. A statement that plans over the table gets an
# error, options in the index or not; the definition prints; DROP INDEX and DROP TABLE work.

setup
{
 CREATE ACCESS METHOD am_gone TYPE INDEX HANDLER bthandler;
 CREATE OPERATOR CLASS am_gone_ops DEFAULT FOR TYPE int USING am_gone AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 btint4cmp(int, int);
 CREATE TABLE ag1 (v int) WITH (autovacuum_enabled = off);
 CREATE TABLE ag2 (v int) WITH (autovacuum_enabled = off);
 CREATE TABLE ag3 (v int) PARTITION BY RANGE (v);
 CREATE TABLE ag31 PARTITION OF ag3 FOR VALUES FROM (0) TO (100) WITH (autovacuum_enabled = off);
 INSERT INTO ag1 SELECT generate_series(1, 10);
 INSERT INTO ag2 SELECT generate_series(1, 20);
 INSERT INTO ag3 SELECT generate_series(1, 30);
 CREATE INDEX ag1_with ON ag1 USING am_gone (v) WITH (fillfactor = 50);
 CREATE INDEX ag1_plain ON ag1 USING am_gone (v);
 CREATE INDEX ag2_with ON ag2 USING am_gone (v) WITH (fillfactor = 50);
 CREATE INDEX ag3_with ON ag3 USING am_gone (v) WITH (fillfactor = 50);
}
setup
{
 SET allow_system_table_mods = on;
 UPDATE pg_am SET amhandler = 4294900000 WHERE amname = 'am_gone';
}

teardown
{
 DROP TABLE IF EXISTS ag1, ag2, ag3;
 DROP ACCESS METHOD am_gone CASCADE;
}

session s1
step read	{ SELECT count(*) FROM ag1; }
step write	{ INSERT INTO ag1 VALUES (11); }
step vacuum	{ VACUUM ag1; }
step analyze	{ ANALYZE ag1; }
step options	{ ALTER INDEX ag1_with SET (fillfactor = 60); }
step def	{ SELECT pg_get_indexdef('ag1_with'::regclass); }
step later	{ DROP INDEX CONCURRENTLY ag1_with; }
step undone	{ BEGIN; DROP INDEX ag1_with; ROLLBACK; }
step drop1	{ DROP INDEX ag1_with; }
step still	{ SELECT count(*) FROM ag1; }
step drop2	{ DROP INDEX ag1_plain; }
step table	{ DROP TABLE ag2; }
step parent	{ DROP INDEX ag3_with; }
step parts	{ SELECT count(*) FROM ag3; }
step left	{ SELECT relname FROM pg_class WHERE relname LIKE 'ag%' ORDER BY 1; }

permutation read write vacuum analyze options def later undone drop1 still drop2 read write vacuum table parent parts left
