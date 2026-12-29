setup
{
  CREATE TABLE rjw_a (id int PRIMARY KEY, v int NOT NULL, note text);
  CREATE TABLE rjw_b (id int, a_id int NOT NULL, w int NOT NULL);
  CREATE TABLE rjw_c (k int, x int NOT NULL);
  INSERT INTO rjw_a SELECT i, i, '' FROM generate_series(1, 5) i;
  INSERT INTO rjw_b SELECT i, (i - 1) % 5 + 1, i * 10 FROM generate_series(1, 15) i;
  INSERT INTO rjw_c SELECT i % 5 + 1, i FROM generate_series(1, 9) i;
  ANALYZE rjw_a, rjw_b, rjw_c;
}
teardown { DROP TABLE rjw_a, rjw_b, rjw_c; }
session s1
setup { BEGIN; }
step chg { UPDATE rjw_a SET v = v + 100 WHERE id = 2; }
step c { COMMIT; }
session s2
step hash { SET enable_nestloop = off; SET enable_mergejoin = off; }
step merge { SET enable_nestloop = off; SET enable_hashjoin = off; }
step nest { SET enable_mergejoin = off; SET enable_hashjoin = off; }
step mat { SET enable_mergejoin = off; SET enable_hashjoin = off; SET enable_indexscan = off; SET enable_bitmapscan = off; }
step upd { UPDATE rjw_a a SET v = a.v + b.w, note = 'b' || b.id FROM rjw_b b WHERE b.a_id = a.id AND b.id BETWEEN 6 AND 10 AND b.w > (SELECT min(x) FROM rjw_c c WHERE c.k = b.a_id) RETURNING a.id, a.v, a.note; }
step del { DELETE FROM rjw_a a USING rjw_b b WHERE b.a_id = a.id AND b.id IN (1, 7) AND (SELECT count(*) FROM rjw_c c WHERE c.k = b.a_id AND c.x < b.w) > 0 RETURNING a.id, a.v, b.id; }
step own { UPDATE rjw_a a SET v = a.v + b.w, note = 'b' || b.id FROM rjw_b b WHERE b.a_id = a.id AND b.id BETWEEN 6 AND 10 AND a.v < 50 + (SELECT min(x) FROM rjw_c c WHERE c.k = a.id) RETURNING a.id, a.v, a.note; }
step both { UPDATE rjw_a a SET v = a.v + b.w, note = 'b' || b.id FROM rjw_b b WHERE b.a_id = a.id AND b.id BETWEEN 6 AND 10 AND a.v < 500 + b.w + (SELECT min(x) FROM rjw_c c WHERE c.k = b.a_id) RETURNING a.id, a.v, a.note; }
step in { DELETE FROM rjw_a WHERE id IN (SELECT a_id FROM rjw_b b WHERE b.id BETWEEN 6 AND 10 AND (b.w = 80 OR EXISTS (SELECT 1 FROM rjw_c c WHERE c.k = b.a_id AND c.x < b.w))) RETURNING id, v; }
step sel { SELECT * FROM rjw_a ORDER BY id; }
permutation hash chg upd c sel
permutation hash chg del c sel
permutation hash chg own c sel
permutation hash chg both c sel
permutation hash chg in c sel
permutation merge chg upd c sel
permutation merge chg del c sel
permutation merge chg own c sel
permutation merge chg both c sel
permutation merge chg in c sel
permutation nest chg upd c sel
permutation nest chg del c sel
permutation nest chg own c sel
permutation nest chg both c sel
permutation nest chg in c sel
permutation mat chg upd c sel
permutation mat chg del c sel
permutation mat chg own c sel
permutation mat chg both c sel
permutation mat chg in c sel
