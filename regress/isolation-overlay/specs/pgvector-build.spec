# hnsw and ivfflat built by parallel workers: every row is in the index, one that does not fit stops the build, and the
# memory of a parallel build is 4 MiB less than maintenance_work_mem, which the notice of the smallest one shows.

setup
{
  SET client_min_messages = warning;
  CREATE EXTENSION vector;
  CREATE TABLE vp (id int, v vector) WITH (parallel_workers = 2);
  INSERT INTO vp SELECT i, ARRAY[i, i % 7, i % 11]::vector FROM generate_series(1, 150) i;
  INSERT INTO vp SELECT id + 150, v FROM vp WHERE id % 3 = 0;
  INSERT INTO vp VALUES (0, NULL);
}

teardown { DROP TABLE vp; DROP EXTENSION vector; }

session s1
setup
{
  SET enable_seqscan = off; SET hnsw.ef_search = 1000; SET ivfflat.probes = 5;
  SET max_parallel_maintenance_workers = 2; SET maintenance_work_mem = '64MB';
}
step hnsw { CREATE INDEX vp_h ON vp USING hnsw ((v::vector(3)) vector_l2_ops); }
step ivfflat { CREATE INDEX vp_i ON vp USING ivfflat ((v::vector(3)) vector_l2_ops) WITH (lists = 5); }
step hnswc { CREATE INDEX CONCURRENTLY vp_h ON vp USING hnsw ((v::vector(3)) vector_l2_ops); }
step ivfflatc { CREATE INDEX CONCURRENTLY vp_i ON vp USING ivfflat ((v::vector(3)) vector_l2_ops) WITH (lists = 5); }
step full { SET maintenance_work_mem = '3073kB'; }
step count { SELECT count(*), count(DISTINCT id), sum(id) FROM (SELECT id FROM vp ORDER BY v::vector(3) <-> '[0,0,0]') s; }
step near { SELECT array_agg(id ORDER BY id) FROM (SELECT id FROM vp ORDER BY v::vector(3) <-> '[9,2,9]' LIMIT 2) s; }
step droph { DROP INDEX vp_h; }
step dropi { DROP INDEX vp_i; }
step short { INSERT INTO vp VALUES (999, '[1,2]'); }

permutation hnsw count near droph ivfflat count near dropi
permutation full hnsw count near droph
permutation hnswc count near droph ivfflatc count near dropi
permutation short hnsw ivfflat hnswc ivfflatc
