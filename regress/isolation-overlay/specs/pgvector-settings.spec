# What pgvector 1.0.0 answers about its settings, plans and indexes: no index without a LIMIT, the settings in EXPLAIN,
# the values an index cannot hold, and rows at a distance that is no number behind all others.

setup
{
  SET client_min_messages = warning;
  CREATE EXTENSION vector;
  CREATE TABLE vt (id int, v vector(3), w vector(3000), b vector(9000));
}
setup
{
  INSERT INTO vt SELECT i, ARRAY[i, i, i]::vector FROM generate_series(1, 2000) i;
  INSERT INTO vt VALUES (3000, '[3e38,3e38,3e38]'), (3001, '[-3e38,3e38,3e38]');
  CREATE INDEX vt_h ON vt USING hnsw (v vector_l2_ops);
  CREATE INDEX vt_i ON vt USING ivfflat (v vector_ip_ops) WITH (lists = 1);
  ANALYZE vt;
}

teardown { DROP TABLE vt; DROP EXTENSION vector; }

session s1
# A library's settings are known once one of its functions has run.
setup { SELECT '[1]'::vector; }
step defaults { SHOW hnsw.iterative_scan; SHOW ivfflat.probes; }
step probes0 { SET ivfflat.probes = 0; }
step all { EXPLAIN (COSTS OFF) SELECT id FROM vt ORDER BY v <-> '[1,2,3]'; }
step some { EXPLAIN (COSTS OFF) SELECT id FROM vt ORDER BY v <-> '[1,2,3]' LIMIT 5; }
step set { SET hnsw.ef_search = 30; SET ivfflat.probes = 2; }
step settings { EXPLAIN (COSTS OFF, SETTINGS) SELECT id FROM vt ORDER BY v <-> '[1,2,3]' LIMIT 5; }
step nan { SET enable_seqscan = off; SET enable_sort = off; SELECT id, v <#> '[1.0384593717069655e34,-1.0384593717069655e34,1]' FROM vt ORDER BY v <#> '[1.0384593717069655e34,-1.0384593717069655e34,1]' LIMIT 4 OFFSET 1998; }
step nanp { EXPLAIN (COSTS OFF) SELECT id, v <#> '[1.0384593717069655e34,-1.0384593717069655e34,1]' FROM vt ORDER BY v <#> '[1.0384593717069655e34,-1.0384593717069655e34,1]' LIMIT 4 OFFSET 1998; }
step wide { CREATE INDEX ON vt USING hnsw (w vector_l2_ops); }
step wider { CREATE INDEX ON vt USING ivfflat (b vector_l2_ops); }
step valid { SELECT count(*), bool_and(amvalidate(c.oid)) FROM pg_opclass c JOIN pg_am a ON a.oid = opcmethod WHERE amname IN ('hnsw', 'ivfflat'); }
step property { SELECT amname, pg_index_column_has_property(i::regclass, 1, 'distance_orderable') FROM (VALUES ('hnsw', 'vt_h'), ('ivfflat', 'vt_i')) s (amname, i); }
step dims { SELECT vector_dims('[1,0,0,2,0]'::vector::sparsevec), extversion FROM pg_extension WHERE extname = 'vector'; }

permutation defaults probes0 all some set settings nan nanp wide wider valid property dims
