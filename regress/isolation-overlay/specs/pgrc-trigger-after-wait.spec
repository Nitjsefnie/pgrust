# An UPDATE of a column table or a partitioned one that waited for another session's change, with statement triggers behind it.

setup
{
 CREATE TABLE ptw_t (id int, k int, v int, note text) USING pgrcolumnar;
 INSERT INTO ptw_t SELECT i, i % 3, i, 'n' || i FROM generate_series(1, 8) i;
 CREATE TABLE ptw_h (LIKE ptw_t);
 INSERT INTO ptw_h SELECT * FROM ptw_t;
 CREATE TABLE ptw_p (LIKE ptw_t) PARTITION BY LIST (k);
 CREATE TABLE ptw_p0 PARTITION OF ptw_p FOR VALUES IN (0);
 CREATE TABLE ptw_p1 PARTITION OF ptw_p DEFAULT;
 INSERT INTO ptw_p SELECT * FROM ptw_t;
 CREATE TABLE ptw_c (k int, x int);
 INSERT INTO ptw_c SELECT i % 3, i FROM generate_series(1, 6) i;
 CREATE TABLE ptw_log (what text, n int, total int);
 CREATE FUNCTION ptw_f() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN INSERT INTO ptw_log SELECT TG_TABLE_NAME || ' ' || TG_NAME, count(*), sum(v) FROM o; RETURN NULL; END$$;
 CREATE TRIGGER any_col AFTER UPDATE ON ptw_t REFERENCING OLD TABLE AS o FOR EACH STATEMENT EXECUTE FUNCTION ptw_f();
 CREATE TRIGGER any_col AFTER UPDATE ON ptw_h REFERENCING OLD TABLE AS o FOR EACH STATEMENT EXECUTE FUNCTION ptw_f();
 CREATE FUNCTION ptw_g() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN INSERT INTO ptw_log VALUES (TG_TABLE_NAME || ' ' || TG_NAME); RETURN NULL; END$$;
 CREATE TRIGGER any_col AFTER UPDATE ON ptw_p REFERENCING OLD TABLE AS o FOR EACH STATEMENT EXECUTE FUNCTION ptw_f();
 CREATE TRIGGER of_v AFTER UPDATE OF v ON ptw_t FOR EACH STATEMENT EXECUTE FUNCTION ptw_g();
 CREATE TRIGGER of_note AFTER UPDATE OF note ON ptw_t FOR EACH STATEMENT EXECUTE FUNCTION ptw_g();
 CREATE TRIGGER of_v AFTER UPDATE OF v ON ptw_p FOR EACH STATEMENT EXECUTE FUNCTION ptw_g();
 CREATE TRIGGER of_note AFTER UPDATE OF note ON ptw_p FOR EACH STATEMENT EXECUTE FUNCTION ptw_g();
}
teardown { DROP TABLE ptw_t, ptw_h, ptw_p, ptw_c, ptw_log; DROP FUNCTION ptw_f(), ptw_g(); }

session s1
setup { BEGIN; }
step chg { UPDATE ptw_t SET v = 3 WHERE id < 5; }
step chh { UPDATE ptw_h SET v = 3 WHERE id < 5; }
step chp { UPDATE ptw_p SET v = 3 WHERE id < 5; }
step c { COMMIT; }

session s2
step upd { UPDATE ptw_t SET v = v + 1; }
step sub { UPDATE ptw_t t SET v = t.v + (SELECT max(x) FROM ptw_c c WHERE c.k = t.k); }
step heap { UPDATE ptw_h SET v = v + 1; }
step part { UPDATE ptw_p SET v = v + 1; }
step sel { SELECT * FROM ptw_log ORDER BY what, n, total; SELECT * FROM ptw_t ORDER BY id; }

permutation chg upd c sel
permutation chg sub c sel
permutation chh heap c sel
permutation chp part c sel
