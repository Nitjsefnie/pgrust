# A statement sent again with other constants is planned in the form that won before (pgrust). What a cursor over it can do,
# WHERE CURRENT OF and FETCH BACKWARD, is read from its own plan as written, not from the earlier statement's.

setup
{
 CREATE TABLE cof_t (id int PRIMARY KEY, a int, k int, v int, note text);
 INSERT INTO cof_t SELECT g, CASE WHEN g % 3 = 0 THEN 1 WHEN g % 50 = 7 THEN 6 ELSE 100 + g % 5000 END, g % 300, g, '' FROM generate_series(1, 3000) g;
 CREATE INDEX ON cof_t (a);
 CREATE TABLE cof_s (k int, v int);
 INSERT INTO cof_s SELECT g % 300, g FROM generate_series(1, 6000) g;
 CREATE FUNCTION cof_mark(p int) RETURNS int LANGUAGE plpgsql AS $$
 DECLARE c CURSOR FOR SELECT id FROM cof_t WHERE a = p AND v > (SELECT min(s.v) FROM cof_s s WHERE s.k = cof_t.k) ORDER BY id;
  n int := 0;
 BEGIN
  FOR r IN c LOOP UPDATE cof_t SET note = 'x' WHERE CURRENT OF c; n := n + 1; EXIT WHEN n = 3; END LOOP;
  RETURN n;
 END $$;
 ANALYZE cof_t, cof_s;
}

teardown { DROP FUNCTION cof_mark(int); DROP TABLE cof_t, cof_s; }

session s
step few { BEGIN; DECLARE c CURSOR FOR SELECT id, v FROM cof_t WHERE a = 6 AND v > (SELECT min(s.v) FROM cof_s s WHERE s.k = cof_t.k) ORDER BY id; FETCH 2 FROM c; ROLLBACK; }
step many { BEGIN; DECLARE c CURSOR FOR SELECT id, v FROM cof_t WHERE a = 1 AND v > (SELECT min(s.v) FROM cof_s s WHERE s.k = cof_t.k) ORDER BY id; FETCH 2 FROM c; }
step current { UPDATE cof_t SET note = 'y' WHERE CURRENT OF c RETURNING id; }
step back { FETCH BACKWARD 1 FROM c; }
step end { ROLLBACK; }
step mark6 { SELECT cof_mark(6); }
step mark1 { SELECT cof_mark(1); }

permutation few many current back end
permutation many current back end
permutation mark6 mark1
