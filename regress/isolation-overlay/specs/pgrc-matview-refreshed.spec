# The rows of a materialized view, and those of COPY FREEZE, are loaded frozen: a statement whose snapshot is older than the
# load sees them, from a column table too. A view without data raises.

setup
{
  CREATE TABLE mr_src (id int);
  INSERT INTO mr_src SELECT generate_series(1, 300);
  CREATE MATERIALIZED VIEW mr_v USING pgrcolumnar AS SELECT id FROM mr_src;
  CREATE MATERIALIZED VIEW mr_big USING pgrcolumnar AS SELECT i AS id FROM generate_series(1, 200000) i;
  CREATE MATERIALIZED VIEW mr_none USING pgrcolumnar AS SELECT id FROM mr_src WITH NO DATA;
}

teardown
{
  DROP MATERIALIZED VIEW mr_v, mr_big, mr_none;
  DROP TABLE mr_src;
}

session s1
step b       { BEGIN; REFRESH MATERIALIZED VIEW mr_v; REFRESH MATERIALIZED VIEW mr_big; }
step c       { COMMIT; }

session s2
step prep    { PREPARE p AS SELECT count(*), max(id) FROM mr_v; EXECUTE p; }
step exec    { EXECUTE p; }
step prepbig { PREPARE q AS SELECT count(*), max(id) FROM mr_big; EXECUTE q; }
step execbig { EXECUTE q; }
step rr      { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM mr_src; }
step read    { SELECT count(*), max(id) FROM mr_v; SELECT count(*), max(id) FROM mr_big; SELECT s.id FROM mr_src s LEFT JOIN mr_v v USING (id) WHERE v.id IS NULL; }
step end     { COMMIT; }
step none    { SELECT count(*) FROM mr_none; }
step nonejoin { SELECT count(*) FROM mr_src s JOIN mr_none USING (id); }
step nonesample { SELECT count(*) FROM mr_none TABLESAMPLE system (100); }
step nonetid { SELECT * FROM mr_none WHERE ctid = '(0,1)'; }
step noneplan { EXPLAIN (COSTS off) SELECT * FROM mr_none WHERE id = 1 AND false; }

session s3
step freeze  { BEGIN; CREATE TABLE mr_f (id int) USING pgrcolumnar; COPY mr_f FROM PROGRAM 'seq 1 70' (FREEZE); COMMIT; }
step frozen  { DROP TABLE mr_f; }

session s4
step old     { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM mr_src; }
step see     { SELECT count(*), max(id) FROM mr_f; COMMIT; }

permutation prep b exec c exec
permutation prepbig b execbig c execbig
permutation rr b c read end
permutation old freeze see frozen
permutation none nonejoin nonesample nonetid noneplan
