# An iterative scan of hnsw that goes on while a VACUUM marks the elements it has met as deleted: it leaves them out. The
# VACUUM is slow, so that the scans below begin and go on again and again at each of its stages.

setup
{
  SET client_min_messages = warning;
  CREATE EXTENSION vector;
  CREATE TABLE vr (id int, v vector(3)) WITH (autovacuum_enabled = off);
  INSERT INTO vr SELECT i, ARRAY[i, i, i]::vector FROM generate_series(1, 1500) i ORDER BY i * 7919 % 1501;
  CREATE INDEX vr_h ON vr USING hnsw (v vector_l2_ops) WITH (m = 4, ef_construction = 16);
  DELETE FROM vr WHERE id % 10 <> 0;
  CREATE TABLE done (n int);
}

teardown { DROP TABLE vr, done; DROP EXTENSION vector; }

session s1
setup { SET enable_seqscan = off; SET enable_sort = off; SET hnsw.ef_search = 2; SET hnsw.iterative_scan = relaxed_order; }
step scans {
  DO $$
  DECLARE c refcursor; x int; n int; ended bool := false;
  BEGIN
    WHILE NOT ended LOOP
      ended := EXISTS (SELECT FROM done);
      OPEN c FOR SELECT id FROM vr ORDER BY v <-> '[700,700,700]' LIMIT 100;
      n := 0;
      LOOP
        FETCH c INTO x; EXIT WHEN NOT FOUND; n := n + 1;
        PERFORM pg_sleep(0.03);
      END LOOP;
      CLOSE c;
    END LOOP;
  END $$;
}

session s2
setup { SET vacuum_cost_delay = 20; SET vacuum_cost_limit = 1; }
step vacuum { VACUUM vr; }
step end { INSERT INTO done VALUES (1); }

permutation vacuum(*) scans(*) end
