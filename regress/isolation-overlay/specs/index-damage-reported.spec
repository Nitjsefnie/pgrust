# A page of an index that cannot be read, met by the threads that walk the index for a wide range: the client gets the
# error. Seen from a client of its own, since the message names files whose numbers differ.

setup
{
  SET client_min_messages = warning;
  CREATE EXTENSION dblink;
  CREATE EXTENSION pg_buffercache;
  CREATE TABLE dm (id int, v int, t text) WITH (autovacuum_enabled = off);
  INSERT INTO dm SELECT g, g * 7919 % 200000, 'x' || g FROM generate_series(1, 200000) g;
  CREATE INDEX dm_v ON dm (v);
  ANALYZE dm;
  CREATE FUNCTION seen(q text) RETURNS text LANGUAGE plpgsql AS $$
  DECLARE n text;
  BEGIN
    PERFORM dblink_connect('c', 'dbname=' || current_database());
    SELECT r INTO n FROM dblink('c', q) AS t (r text);
    PERFORM dblink_disconnect('c');
    RETURN coalesce(n, 'no row');
  EXCEPTION WHEN OTHERS THEN
    PERFORM dblink_disconnect('c');
    RETURN SQLSTATE || ' ' || regexp_replace(SQLERRM, 'base/\d+/\d+', 'FILE');
  END $$;
}
setup { CHECKPOINT; }

teardown { DROP TABLE dm; DROP FUNCTION seen; DROP EXTENSION dblink, pg_buffercache; }

session s1
step before { SELECT seen('SELECT count(t) FROM dm WHERE v BETWEEN 5000 AND 60000'); }
step damage {
  DO $$
  DECLARE p text := pg_relation_filepath('dm_v'); b bytea := pg_read_binary_file(p); o oid;
  BEGIN
    PERFORM buffers_evicted FROM pg_buffercache_evict_relation('dm_v');
    o := lo_from_bytea(0, set_byte(b, 100 * 8192 + 777, get_byte(b, 100 * 8192 + 777) # 16));
    PERFORM lo_export(o, p);
    PERFORM lo_unlink(o);
  END $$;
}
step wide { SELECT seen('SELECT count(t) FROM dm WHERE v BETWEEN 5000 AND 60000'); }
step groups { SELECT seen('SELECT count(*) FROM (SELECT t FROM dm WHERE v BETWEEN 5000 AND 60000 GROUP BY t) s'); }

permutation before damage wide groups
