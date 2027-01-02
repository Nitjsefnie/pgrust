# pgvector's hnsw and ivfflat walked by distance while another session writes and vacuums. A query with a sub-select
# keeps the index the settings ask for: its rows are the walk's, which has no NULL.

setup
{
  SET client_min_messages = warning;
  CREATE EXTENSION vector;
  CREATE TABLE vw (id int, v vector(3)) WITH (autovacuum_enabled = off);
  INSERT INTO vw SELECT i, ARRAY[i, i, i]::vector FROM generate_series(1, 200) i;
  INSERT INTO vw VALUES (0, NULL);
  CREATE TABLE vh (LIKE vw) WITH (autovacuum_enabled = off);
  INSERT INTO vh SELECT * FROM vw;
  CREATE TABLE vb (b varbit(3));
  CREATE INDEX vw_i ON vw USING ivfflat (v vector_l2_ops) WITH (lists = 1);
  CREATE INDEX vh_i ON vh USING hnsw (v vector_l2_ops);
}
setup { ANALYZE vw; }
setup { ANALYZE vh; }

teardown { DROP TABLE vw, vh, vb; DROP EXTENSION vector; }

session s1
setup { SET enable_seqscan = off; SET hnsw.ef_search = 400; }
step planf { EXPLAIN (COSTS OFF) SELECT id FROM vw ORDER BY v <-> (SELECT '[3,3,3]'::vector) LIMIT 3; }
step planh { EXPLAIN (COSTS OFF) SELECT id FROM vh ORDER BY v <-> (SELECT '[3,3,3]'::vector) LIMIT 3; }
step countf { SELECT count(*) FROM (SELECT * FROM vw ORDER BY v <-> (SELECT NULL::vector)) s; }
step counth { SELECT count(*) FROM (SELECT * FROM vh ORDER BY v <-> (SELECT NULL::vector)) s; }
step nearf { SELECT id FROM vw ORDER BY v <-> (SELECT '[3.1,3.1,3.1]'::vector) LIMIT 4; }
step nearh { SELECT id FROM vh ORDER BY v <-> (SELECT '[3.1,3.1,3.1]'::vector) LIMIT 4; }
step open {
  BEGIN;
  DECLARE cf CURSOR FOR SELECT id FROM vw ORDER BY v <-> '[3.1,3.1,3.1]';
  DECLARE ch CURSOR FOR SELECT id FROM vh ORDER BY v <-> '[3.1,3.1,3.1]';
}
step fetchf { FETCH 2 FROM cf; }
step fetchh { FETCH 2 FROM ch; }
step close { COMMIT; }
step varbitf { CREATE INDEX ON vb USING ivfflat (b bit_hamming_ops); }
step varbith { CREATE INDEX ON vb USING hnsw (b bit_hamming_ops); }

session s2
step begin { BEGIN; }
step write { INSERT INTO vw VALUES (900, '[3.1,3.1,3.1]'); INSERT INTO vh VALUES (900, '[3.1,3.1,3.1]'); }
step delete { DELETE FROM vw WHERE id IN (2, 3, 4); DELETE FROM vh WHERE id IN (2, 3, 4); }
step commit { COMMIT; }
step vacf { VACUUM vw; }
step vach { VACUUM vh; }

permutation planf planh countf counth
permutation begin write nearf nearh commit nearf nearh
permutation open fetchf fetchh delete vacf vach fetchf fetchh close vacf vach nearf nearh
permutation delete vacf vach write nearf nearh countf counth
permutation varbitf varbith
