# A grouping over a partitioned table, or one with children, counts every row once: the call that ends a worker's share
# reads none of the partitions behind the one its last claim lay in. Fifty runs each, as the workers' order varies.

setup
{
 CREATE TABLE gp (v int, w int) PARTITION BY RANGE (v);
 CREATE TABLE gp1 PARTITION OF gp FOR VALUES FROM (0) TO (10000) WITH (autovacuum_enabled = off);
 CREATE TABLE gp2 PARTITION OF gp FOR VALUES FROM (10000) TO (20000) WITH (autovacuum_enabled = off);
 CREATE TABLE gp3 PARTITION OF gp FOR VALUES FROM (20000) TO (30001) WITH (autovacuum_enabled = off);
 INSERT INTO gp SELECT i, i % 900 FROM generate_series(1, 30000) i;
 CREATE TABLE gi (v int, w int) WITH (autovacuum_enabled = off);
 CREATE TABLE gi2 () INHERITS (gi) WITH (autovacuum_enabled = off);
 INSERT INTO gi SELECT v, w FROM gp WHERE v < 15000;
 INSERT INTO gi2 SELECT v, w FROM gp WHERE v >= 15000;
 ANALYZE gp;
 ANALYZE gi;
 CREATE FUNCTION counts(q text) RETURNS TABLE (answer text, always boolean) LANGUAGE plpgsql AS $$
 DECLARE n int := 0; r text;
 BEGIN
  EXECUTE q INTO answer;
  FOR i IN 1 .. 50 LOOP EXECUTE q INTO r; n := n + (r = answer)::int; END LOOP;
  always := n = 50;
  RETURN NEXT;
 END $$;
}

teardown
{
 DROP FUNCTION counts;
 DROP TABLE gp;
 DROP TABLE gi2, gi;
}

session s1
setup	{ SET min_parallel_table_scan_size = 0; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; }
step keys	{ SELECT * FROM counts('SELECT (count(*), sum(c), max(c))::text FROM (SELECT v, count(*) AS c FROM gp GROUP BY v) s'); }
step few	{ SELECT * FROM counts('SELECT (count(*), sum(c), max(c))::text FROM (SELECT w, count(*) AS c FROM gp GROUP BY w) s'); }
step children	{ SELECT * FROM counts('SELECT (count(*), sum(c), max(c))::text FROM (SELECT w, count(*) AS c FROM gi GROUP BY w) s'); }
step join	{ SELECT * FROM counts('SELECT (count(*), sum(c), max(c))::text FROM (SELECT gi.w, count(*) AS c FROM gi JOIN gp USING (v) GROUP BY gi.w) s'); }

permutation keys few children join
