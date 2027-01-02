# EXPLAIN ANALYZE of grouping sets: PostgreSQL's aggregate reads its input once and folds each row by every set, so the
# nodes below it show their rows, and the rows their filters removed, once, however many sets there are and however
# this server walks the input (once per set over a plain scan or a hash join of scans, once in all over the rest).

setup
{
 CREATE TABLE gc_a (k int, v int);
 CREATE TABLE gc_b (k int, t text);
 INSERT INTO gc_a SELECT i % 1000, i FROM generate_series(1, 30000) i;
 INSERT INTO gc_b SELECT i, 'x' || i % 5 FROM generate_series(0, 999) i;
 CREATE INDEX gc_a_v ON gc_a (v);
 CREATE FUNCTION gc_counts(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
 DECLARE l text;
 BEGIN
  FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
   IF l ~ 'actual|Removed|Heap Blocks|Index Searches|Heap Fetches' THEN RETURN NEXT l; END IF;
  END LOOP;
 END $$;
}
setup { VACUUM ANALYZE gc_a; }
setup { VACUUM ANALYZE gc_b; }

teardown
{
 DROP FUNCTION gc_counts(text);
 DROP TABLE gc_a, gc_b;
}

session s1
setup
{
 SET max_parallel_workers_per_gather = 0;
 SET enable_mergejoin = off; SET enable_nestloop = off; SET enable_sort = off;
}
step rollup_join	{ SELECT gc_counts('SELECT t, k % 3, count(*) FROM gc_a JOIN gc_b USING (k) GROUP BY ROLLUP (1, 2)'); }
step sets_join		{ SELECT gc_counts('SELECT t, k % 3, count(*) FROM gc_a JOIN gc_b USING (k) WHERE v % 2 = 0 GROUP BY GROUPING SETS ((1), (2), ())'); }
step no_empty_join	{ SELECT gc_counts('SELECT t, k % 3, count(*) FROM gc_a JOIN gc_b USING (k) WHERE v % 2 = 0 GROUP BY GROUPING SETS ((1), (2))'); }
step sets_scan		{ SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a GROUP BY GROUPING SETS ((1), (2))'); }
step cube_filter	{ SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a WHERE v % 2 = 0 GROUP BY CUBE (1, 2)'); }
step having		{ SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a WHERE v % 2 = 0 GROUP BY GROUPING SETS ((1), (2)) HAVING count(*) > 3000'); }
step subquery		{ SELECT gc_counts('SELECT a, b, count(*) FROM (SELECT v % 10 a, v % 3 b FROM gc_a WHERE v % 2 = 0 OFFSET 0) s WHERE a <> 4 GROUP BY GROUPING SETS ((1), (2), ())'); }
step under_sort		{ SELECT gc_counts('SELECT t, k % 3, count(*) FROM gc_a JOIN gc_b USING (k) GROUP BY ROLLUP (1, 2) ORDER BY 3, 1, 2'); }
step top_scan		{ SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a WHERE k % 2 = 0 GROUP BY GROUPING SETS ((1), (2)) ORDER BY 3, 1, 2 LIMIT 4'); }
step top_having		{ SELECT gc_counts('SELECT v % 10, k % 3, count(*) FROM gc_a WHERE v % 2 = 0 GROUP BY CUBE (1, 2) HAVING count(*) > 3000 ORDER BY 3, 1, 2 LIMIT 2'); }
step top_append		{ SELECT gc_counts('SELECT a % 10, a % 3, count(*) FROM (SELECT v a FROM gc_a UNION ALL SELECT k FROM gc_b) s WHERE a % 2 = 0 GROUP BY CUBE (1, 2) HAVING count(*) > 3000 ORDER BY 3, 1, 2 LIMIT 2'); }
step bitmap
{
 SET enable_seqscan = off; SET enable_indexscan = off;
 SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a WHERE v < 2000 AND k % 2 = 0 GROUP BY GROUPING SETS ((1), (2))');
}
step index
{
 SET enable_indexscan = on; SET enable_bitmapscan = off;
 SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a WHERE v < 2000 AND k % 2 = 0 GROUP BY GROUPING SETS ((1), (2))');
}
step index_only		{ SELECT gc_counts('SELECT v % 10, v % 3, count(*) FROM gc_a WHERE v < 2000 GROUP BY GROUPING SETS ((1), (2))'); }

permutation rollup_join sets_join no_empty_join sets_scan cube_filter having subquery under_sort top_scan top_having top_append bitmap index index_only
