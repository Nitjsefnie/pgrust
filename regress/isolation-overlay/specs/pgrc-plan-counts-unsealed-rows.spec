# The planner and ANALYZE count the rows of a column-store table that no VACUUM has sealed into parts yet: before its first
# VACUUM (estimated as one row before, so every join was a nested loop) and beside parts (those rows left out before).

setup { CREATE FUNCTION pcu_plan(q text, OUT node text, OUT rows float8) LANGUAGE plpgsql AS $$ DECLARE j json; BEGIN EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j; j := j->0->'Plan'; IF j->>'Node Type' = 'ModifyTable' THEN j := j->'Plans'->0; END IF; node := j->>'Node Type'; rows := j->>'Plan Rows'; END $$; }
setup { CREATE TABLE pcu (i int, t text) USING pgrcolumnar; CREATE TABLE pcv (i int, t text) USING pgrcolumnar; }
teardown { DROP TABLE pcu, pcv; DROP FUNCTION pcu_plan(text); }

session s1
step fill      { INSERT INTO pcu SELECT i, repeat('y', 300) || i FROM generate_series(1, 30000) i; INSERT INTO pcv SELECT * FROM pcu; }
step begin     { BEGIN; }
step commit    { COMMIT; }
step more      { INSERT INTO pcu SELECT i, repeat('y', 300) || i FROM generate_series(30001, 60000) i; }
step analyze   { ANALYZE pcu; ANALYZE pcv; }
step vacuum    { VACUUM pcu; }
step index     { CREATE INDEX ON pcu (i); }
step class     { SELECT reltuples, relpages > 1000 AS pages FROM pg_class WHERE relname = 'pcu'; }
step unknown   { SELECT rows > 10000 AS many FROM pcu_plan('SELECT * FROM pcu'); }
step scan      { SELECT round(rows / 10000) AS tenthousands FROM pcu_plan('SELECT * FROM pcu'); }
step update    { SELECT node, round(rows / 10000) AS tenthousands FROM pcu_plan('UPDATE pcv SET t = pcu.t FROM pcu WHERE pcu.i = pcv.i'); }

permutation fill unknown analyze class scan update index class scan
permutation begin fill unknown analyze class scan update commit
permutation fill vacuum analyze more scan analyze class scan update
