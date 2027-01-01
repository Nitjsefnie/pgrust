# A grouping over an index-only scan counts every row once, where its table lives until the worker's last claim: with
# more than one worker and with none, over keys by value and texts, beside a DISTINCT aggregate.

setup
{
 CREATE TABLE gi (v int, t text) WITH (autovacuum_enabled = off);
 INSERT INTO gi SELECT i, 'n' || i % 4 FROM generate_series(1, 30000) i;
 CREATE INDEX gi_v ON gi (v);
 CREATE INDEX gi_t ON gi (t);
 ANALYZE gi;
}

teardown
{
 DROP TABLE gi;
}

session s1
setup	{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step serial	{ SET max_parallel_workers_per_gather = 0; }
step vacuum	{ VACUUM gi; }
step few	{ SELECT v % 5 AS k, count(*), sum(v) FROM gi WHERE v < 2000 GROUP BY 1 ORDER BY 1; }
step many	{ SELECT count(*), sum(c), max(c) FROM (SELECT v % 900 AS k, count(*) AS c FROM gi WHERE v < 27000 GROUP BY 1) s; }
step texts	{ SELECT t, count(*) FROM gi WHERE t > 'n0' GROUP BY t ORDER BY t; }
step twice	{ SELECT count(DISTINCT v % 10), count(*) FROM gi WHERE v < 2000; }
step sets	{ SELECT v % 2 AS a, v % 3 AS b, count(*) FROM gi WHERE v < 2000 GROUP BY GROUPING SETS ((1), (2), ()) ORDER BY 1, 2; }

permutation few many texts twice sets serial few many texts twice sets vacuum few many texts twice sets
