# A write of foreign tables runs by rows through postgres_fdw: rows of a batch are sent before another write's trigger
# looks for them, and a foreign child feeds no transition table.
setup
{
  CREATE EXTENSION postgres_fdw;
  DO $d$ BEGIN EXECUTE format('CREATE SERVER fw_loop FOREIGN DATA WRAPPER postgres_fdw OPTIONS (dbname %L, port %L)', current_database(), current_setting('port')); END $d$;
  CREATE USER MAPPING FOR CURRENT_USER SERVER fw_loop;
  CREATE TABLE fw_far (a text, b int);
  CREATE FOREIGN TABLE fw_t (a text, b int) SERVER fw_loop OPTIONS (table_name 'fw_far', batch_size '10');
  CREATE TABLE fw_near (a text, b int);
  CREATE FUNCTION fw_count() RETURNS trigger LANGUAGE plpgsql AS $f$
    BEGIN RAISE NOTICE '%: % rows', TG_OP, (SELECT count(*) FROM fw_t); RETURN CASE TG_OP WHEN 'DELETE' THEN OLD ELSE NEW END; END $f$;
  CREATE TRIGGER fw_near_count BEFORE INSERT OR UPDATE OR DELETE ON fw_near FOR EACH ROW EXECUTE FUNCTION fw_count();
  CREATE TABLE fw_part (a text, b int) PARTITION BY LIST (a);
  CREATE TABLE fw_part_near PARTITION OF fw_part FOR VALUES IN ('near');
  CREATE TABLE fw_part_far (a text, b int);
  CREATE FOREIGN TABLE fw_part_f PARTITION OF fw_part FOR VALUES IN ('far') SERVER fw_loop OPTIONS (table_name 'fw_part_far');
  CREATE FUNCTION fw_seen() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN RAISE NOTICE '% on %', TG_OP, TG_TABLE_NAME; RETURN NULL; END $f$;
}
# the wrapper's own connection sees the tables once they are committed
setup { INSERT INTO fw_part VALUES ('near', 1), ('far', 2), ('far', 3); }
teardown
{
  DROP TABLE fw_part, fw_part_far, fw_near, fw_far CASCADE;
  DROP EXTENSION postgres_fdw CASCADE;
  DROP FUNCTION fw_count(), fw_seen();
}

session s1
setup { SET client_min_messages = notice; }
step ins { WITH t AS (INSERT INTO fw_near VALUES ('a', 1), ('b', 2), ('c', 3) RETURNING *) INSERT INTO fw_t SELECT * FROM t; }
step upd { WITH t AS (UPDATE fw_near SET b = b + 10 RETURNING *) INSERT INTO fw_t SELECT * FROM t; }
step del { WITH t AS (DELETE FROM fw_near RETURNING *) INSERT INTO fw_t SELECT * FROM t; }
step far { SELECT * FROM fw_far ORDER BY a, b; }
step ret { UPDATE fw_part SET b = b * 2 WHERE b > 1 RETURNING tableoid::regclass, *; }
step gone { DELETE FROM fw_part WHERE b = 3 RETURNING *; }
step part { SELECT tableoid::regclass, * FROM fw_part ORDER BY a, b; }
step trans {
  CREATE TRIGGER t1 AFTER INSERT ON fw_part REFERENCING NEW TABLE AS n FOR EACH STATEMENT EXECUTE FUNCTION fw_seen();
  CREATE TRIGGER t2 AFTER UPDATE ON fw_part REFERENCING OLD TABLE AS o NEW TABLE AS n FOR EACH STATEMENT EXECUTE FUNCTION fw_seen();
  CREATE TRIGGER t3 AFTER DELETE ON fw_part REFERENCING OLD TABLE AS o FOR EACH STATEMENT EXECUTE FUNCTION fw_seen();
}
step tins { INSERT INTO fw_part VALUES ('far', 4); }
step tupd { UPDATE fw_part SET b = b + 1; }
step tdel { DELETE FROM fw_part; }
step batch { ALTER FOREIGN TABLE fw_part_f OPTIONS (ADD batch_size '10'); }
step tnear { INSERT INTO fw_part VALUES ('near', 5); }

permutation ins far upd far del far
permutation ret gone part
permutation trans tins tupd tdel tnear part
permutation trans batch tins part
