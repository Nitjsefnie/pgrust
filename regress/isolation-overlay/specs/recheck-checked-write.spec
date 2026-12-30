# Joined writes with a check that reads a subquery, beside a concurrent update.

setup
{
 CREATE TABLE rcw_t (id int, k int, v int);
 CREATE TABLE rcw_o (k int, w int);
 CREATE TABLE rcw_c (k int, x int);
 INSERT INTO rcw_t SELECT i, i, i FROM generate_series(1, 4) i;
 INSERT INTO rcw_o SELECT i, i * 10 FROM generate_series(1, 6) i;
 INSERT INTO rcw_c SELECT i % 4 + 1, i FROM generate_series(1, 9) i;
 ANALYZE rcw_t, rcw_o, rcw_c;
 CREATE ROLE rcw_u;
 GRANT ALL ON rcw_t, rcw_o, rcw_c TO rcw_u;
 ALTER TABLE rcw_t ENABLE ROW LEVEL SECURITY;
 CREATE VIEW rcw_vi AS SELECT * FROM rcw_t WHERE k <= (SELECT max(x) FROM rcw_c) WITH CHECK OPTION;
 CREATE VIEW rcw_vs AS SELECT * FROM rcw_t WHERE (SELECT count(*) FROM rcw_c c WHERE c.k = rcw_t.k) > 1 WITH CHECK OPTION;
}
teardown { DROP TABLE rcw_t, rcw_o, rcw_c CASCADE; DROP ROLE rcw_u; }

session s1
setup { BEGIN; }
step chg { UPDATE rcw_t SET v = 3 WHERE id < 3; }
step c { COMMIT; }

session s2
step once { CREATE POLICY p ON rcw_t USING (k <= (SELECT max(x) FROM rcw_c)); SET ROLE rcw_u; }
step row { CREATE POLICY p ON rcw_t USING ((SELECT count(*) FROM rcw_c c WHERE c.k = rcw_t.k) > 1); SET ROLE rcw_u; }
step hash { SET enable_nestloop = off; SET enable_mergejoin = off; }
step merge { SET enable_nestloop = off; SET enable_hashjoin = off; }
step nest { SET enable_mergejoin = off; SET enable_hashjoin = off; }
step upd { UPDATE rcw_t t SET v = t.v + o.w FROM rcw_o o WHERE o.k = t.k; }
step in { UPDATE rcw_t SET v = v + 10 WHERE k IN (SELECT k FROM rcw_o); }
step vi { UPDATE rcw_vi t SET v = t.v + o.w FROM rcw_o o WHERE o.k = t.k; }
step vs { UPDATE rcw_vs t SET v = t.v + o.w FROM rcw_o o WHERE o.k = t.k; }
step mrg { MERGE INTO rcw_t t USING rcw_o o ON o.k = t.k WHEN MATCHED THEN UPDATE SET v = t.v + o.w; }
step mrgd { MERGE INTO rcw_t t USING rcw_o o ON o.k = t.k WHEN MATCHED THEN UPDATE SET v = t.v + o.w WHEN NOT MATCHED BY SOURCE THEN DELETE; }
step sel { RESET ROLE; SELECT * FROM rcw_t ORDER BY id; }

permutation hash once chg upd c sel
permutation hash once chg in c sel
permutation hash once chg mrg c sel
permutation hash once chg mrgd c sel
permutation hash row chg upd c sel
permutation hash row chg in c sel
permutation merge once chg upd c sel
permutation merge once chg in c sel
permutation merge once chg mrg c sel
permutation merge once chg mrgd c sel
permutation merge row chg upd c sel
permutation merge row chg in c sel
permutation nest once chg upd c sel
permutation nest once chg in c sel
permutation nest once chg mrg c sel
permutation nest once chg mrgd c sel
permutation nest row chg upd c sel
permutation nest row chg in c sel
permutation hash chg vi c sel
permutation hash chg vs c sel
permutation merge chg vi c sel
permutation merge chg vs c sel
permutation nest chg vi c sel
permutation nest chg vs c sel
