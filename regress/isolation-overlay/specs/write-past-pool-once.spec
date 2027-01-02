# A write over a join that does not fit the memory pool runs again by rows (pgrust), unless something of its first run
# shows: a BEFORE STATEMENT trigger that has fired fires no second time. PostgreSQL runs each of these at once; here one
# may end in "out of memory". The setting, which PostgreSQL does not know, makes the pool refuse.

setup
{
 CREATE TABLE wpo_t (id int PRIMARY KEY, v int, pad text);
 INSERT INTO wpo_t SELECT g, g, repeat('t', 50) FROM generate_series(1, 8000) g;
 CREATE TABLE wpo_s (id int, v int, pad text);
 INSERT INTO wpo_s SELECT g, g, repeat('s', 300) FROM generate_series(1, 12000) g;
 CREATE SEQUENCE wpo_fired;
 CREATE FUNCTION wpo_f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM nextval('wpo_fired'); RETURN NULL; END $$;
 CREATE TRIGGER b BEFORE UPDATE OR DELETE OR INSERT ON wpo_t FOR EACH STATEMENT EXECUTE FUNCTION wpo_f();
 CREATE FUNCTION wpo_sql() RETURNS void LANGUAGE sql AS $$ UPDATE wpo_t t SET v = s.v + 1, pad = s.pad FROM wpo_s s WHERE s.id = t.id $$;
 CREATE FUNCTION wpo_run(q text) RETURNS text LANGUAGE plpgsql AS $$
 DECLARE before bigint := nextval('wpo_fired');
 BEGIN
  BEGIN EXECUTE q; EXCEPTION WHEN out_of_memory THEN NULL; END;
  RETURN CASE WHEN nextval('wpo_fired') - before - 1 <= 1 THEN 'at most once' ELSE 'again' END;
 END $$;
 ANALYZE wpo_t, wpo_s;
}

teardown { DROP FUNCTION wpo_run(text), wpo_sql(); DROP TABLE wpo_t, wpo_s; DROP FUNCTION wpo_f(); DROP SEQUENCE wpo_fired; }

session s
setup { SET enable_nestloop = off; SET enable_mergejoin = off; SET work_mem = 64; SET pgrust.gravity_test_refuse_debt = on; }
step update { SELECT wpo_run('UPDATE wpo_t t SET v = s.v + 1, pad = s.pad FROM wpo_s s WHERE s.id = t.id'); }
step merge { SELECT wpo_run('MERGE INTO wpo_t t USING wpo_s s ON s.id = t.id WHEN MATCHED THEN UPDATE SET v = s.v + 1, pad = s.pad'); }
step insert { SELECT wpo_run('INSERT INTO wpo_t SELECT s.id + 100000, s.v, s.pad || t.pad FROM wpo_t t JOIN wpo_s s ON s.id = t.id'); }
step sql { SELECT wpo_run('SELECT wpo_sql()'); }
step explain { SELECT wpo_run('EXPLAIN (ANALYZE) UPDATE wpo_t t SET v = s.v + 1, pad = s.pad FROM wpo_s s WHERE s.id = t.id'); }
step delete { SELECT wpo_run('DELETE FROM wpo_t t USING wpo_s s WHERE s.id = t.id AND s.pad > ''a'''); }

permutation update merge insert sql explain delete
