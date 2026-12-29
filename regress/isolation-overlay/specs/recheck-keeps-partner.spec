# A row another session changed is judged again with the very row it was joined to, also where a subquery is asked for each row
# of that join: a scan beside the subquery kept its row, or began again at the first row of its table.

setup
{
  CREATE TABLE rkp_a (id int PRIMARY KEY, v int NOT NULL, note text);
  CREATE TABLE rkp_b (id int, a_id int NOT NULL, w int NOT NULL);
  CREATE TABLE rkp_c (k int, x int NOT NULL);
  INSERT INTO rkp_a SELECT i, i, '' FROM generate_series(1, 5) i;
  INSERT INTO rkp_b SELECT i, (i - 1) % 5 + 1, i * 10 FROM generate_series(1, 15) i;
  INSERT INTO rkp_c SELECT i % 5 + 1, i FROM generate_series(1, 9) i;
  ANALYZE rkp_a, rkp_b, rkp_c;
}
teardown { DROP TABLE rkp_a, rkp_b, rkp_c; }

session s1
setup { BEGIN; }
step chg { UPDATE rkp_a SET v = v + 100 WHERE id = 2; }
step c { COMMIT; }

session s2
setup { SET enable_nestloop = off; SET enable_mergejoin = off; }
step all { SELECT a.id, a.v, b.id FROM rkp_a a JOIN rkp_b b ON b.a_id = a.id WHERE b.w > ALL (SELECT x FROM rkp_c) FOR UPDATE OF a; }
step cor { SELECT a.id, a.v, b.id FROM rkp_a a JOIN rkp_b b ON b.a_id = a.id WHERE b.w > (SELECT min(x) FROM rkp_c c WHERE c.k = b.a_id) FOR UPDATE; }
step two { SELECT a.id, a.v, b.id FROM rkp_a a JOIN rkp_b b ON b.a_id = a.id WHERE b.w > (SELECT min(x) FROM rkp_c c WHERE c.k = b.a_id) AND b.w > ALL (SELECT x FROM rkp_c) AND b.w < 1000 + (SELECT count(*) FROM rkp_c c JOIN rkp_c d USING (k) WHERE c.x < b.id) FOR UPDATE OF a; }
step list { SELECT a.id, a.v, b.id, (SELECT max(x) FROM rkp_c c WHERE c.k = b.a_id) FROM rkp_a a JOIN rkp_b b ON b.a_id = a.id FOR UPDATE OF a; }
step mrg { MERGE INTO rkp_a a USING (SELECT * FROM rkp_b WHERE id < 8) b ON a.id = b.id WHEN MATCHED AND b.w > (SELECT min(x) FROM rkp_c c WHERE c.k = b.a_id) THEN UPDATE SET v = a.v + b.w, note = 'm' WHEN NOT MATCHED THEN INSERT VALUES (b.id, b.w, 'n') RETURNING merge_action(), (SELECT count(*) FROM rkp_c c WHERE c.x < a.id) AS n, a.id, a.v, a.note; }
step sel { SELECT * FROM rkp_a ORDER BY id; }

permutation chg all c
permutation chg cor c
permutation chg two c
permutation chg list c
permutation chg mrg c sel
