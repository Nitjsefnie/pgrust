# Space of pgvector's indexes used again. A hnsw index over sparsevec finds it by its free space map, whose values differ
# in size; an index over vector has no map. ivfflat starts its inserts at the first page with room, also one that an
# earlier VACUUM has emptied.

setup
{
  SET client_min_messages = warning;
  CREATE EXTENSION vector;
  CREATE EXTENSION pg_freespacemap;
  CREATE FUNCTION sv(i int, n int) RETURNS sparsevec LANGUAGE sql IMMUTABLE AS $$
    SELECT (chr(123) || string_agg(k || ':' || (i * k) % 97 + 1, ',') || chr(125) || '/900')::sparsevec FROM generate_series(1, n) k $$;
  CREATE TABLE vs (id int, v sparsevec(900)) WITH (autovacuum_enabled = off);
  INSERT INTO vs SELECT i, sv(i, CASE WHEN i % 2 = 0 THEN 600 ELSE 300 END) FROM generate_series(1, 60) i;
  CREATE INDEX vs_h ON vs USING hnsw (v sparsevec_l2_ops) WITH (m = 8, ef_construction = 64);
  CREATE TABLE vv (id int, v vector(900)) WITH (autovacuum_enabled = off);
  INSERT INTO vv SELECT i, array_fill(i, ARRAY[900])::vector FROM generate_series(1, 30) i;
  CREATE INDEX vv_h ON vv USING hnsw (v vector_l2_ops) WITH (m = 8, ef_construction = 64);
  CREATE INDEX vv_i ON vv USING ivfflat (v vector_l2_ops) WITH (lists = 1);
  CREATE TABLE size AS SELECT pg_relation_size('vs_h') h, pg_relation_size('vv_i') i;
}

teardown { DROP TABLE vs, vv, size; DROP FUNCTION sv; DROP EXTENSION vector, pg_freespacemap; }

session s1
setup { SET enable_seqscan = off; SET hnsw.ef_search = 1000; SET hnsw.iterative_scan = relaxed_order; }
step maps { SELECT pg_relation_size('vs_h', 'fsm') > 0 AS sparse, pg_relation_size('vv_h', 'fsm') AS hnsw, pg_relation_size('vv_i', 'fsm') AS ivfflat; }
step built { SELECT count(*) > 20 AS pages_with_room FROM pg_freespace('vs_h') WHERE avail > 500; }
step small { INSERT INTO vs SELECT i, sv(i, 20) FROM generate_series(101, 150) i; }
step delete { DELETE FROM vs WHERE id <= 60; DELETE FROM vv WHERE id BETWEEN 10 AND 20; }
step last { DELETE FROM vv WHERE id = 30; }
step vacuum { VACUUM vs, vv; }
step found { SELECT count(*) > 20 AS pages_with_room FROM pg_freespace('vs_h') WHERE avail > 2000; }
step again { INSERT INTO vs SELECT i, sv(i, CASE WHEN i % 2 = 0 THEN 600 ELSE 300 END) FROM generate_series(201, 240) i; INSERT INTO vv SELECT i, array_fill(i, ARRAY[900])::vector FROM generate_series(31, 40) i; }
step grown { SELECT pg_relation_size('vs_h') - h < 20000 AS hnsw, pg_relation_size('vv_i') - i AS ivfflat FROM size; }
step rows { SELECT count(*), sum(id) FROM (SELECT id FROM vs ORDER BY v <-> sv(3, 300) LIMIT 400) s; SELECT count(*), sum(id) FROM (SELECT id FROM vv ORDER BY v <-> array_fill(3, ARRAY[900])::vector LIMIT 400) s; }

permutation maps built small grown delete vacuum last vacuum found again grown rows
