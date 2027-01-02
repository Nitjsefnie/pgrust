# An index over integer keys is the same whoever built it: one process, several, or several of which some had more entries
# than their memory holds; a duplicate key is found wherever its two rows were read, dead rows are none

setup
{
    CREATE TABLE ibi (a int, b smallint, n bigint, t text) WITH (autovacuum_enabled = off);
    INSERT INTO ibi SELECT g * 7919::bigint % 100003, g % 300 - 150, CASE WHEN g % 5 > 0 THEN g % 1000 END, repeat('x', 60) FROM generate_series(1, 100000) g;
    INSERT INTO ibi VALUES (200001, 1, 7, 'one'), (200002, 1, 7, 'two');
    CREATE FUNCTION ibi_read() RETURNS TABLE (q text, rows bigint, digest text) LANGUAGE plpgsql SET enable_seqscan = off SET enable_sort = off SET enable_bitmapscan = off AS $$
    BEGIN
        RETURN QUERY SELECT 'a'::text, count(*), md5(string_agg(x.a::text, ',')) FROM (SELECT i.a FROM ibi i ORDER BY i.a DESC) x;
        RETURN QUERY SELECT 'n'::text, count(*), md5(string_agg(coalesce(x.n::text, '-'), ',')) FROM (SELECT i.n FROM ibi i ORDER BY i.n NULLS FIRST) x;
        RETURN QUERY SELECT 'b'::text, count(*), md5(string_agg(x.b || ' ' || x.a, ',')) FROM (SELECT i.b, i.a FROM ibi i ORDER BY i.b DESC, i.a) x;
    END $$;
}

teardown { DROP FUNCTION ibi_read; DROP TABLE ibi; }

session s
step one   { SET max_parallel_maintenance_workers = 0; SET maintenance_work_mem = '64MB'; }
step less  { SET max_parallel_maintenance_workers = 0; SET maintenance_work_mem = '1MB'; }
step many  { SET max_parallel_maintenance_workers = 2; ALTER TABLE ibi SET (parallel_workers = 2); SET maintenance_work_mem = '64MB'; }
step mixed { SET max_parallel_maintenance_workers = 2; ALTER TABLE ibi SET (parallel_workers = 2); SET maintenance_work_mem = '3900kB'; }
step spill { SET max_parallel_maintenance_workers = 2; ALTER TABLE ibi SET (parallel_workers = 2); SET maintenance_work_mem = '600kB'; }
step build { CREATE UNIQUE INDEX ibi_a ON ibi (a); CREATE INDEX ibi_n ON ibi (n NULLS FIRST); CREATE INDEX ibi_b ON ibi (b DESC, a); SELECT * FROM ibi_read(); DROP INDEX ibi_a, ibi_n, ibi_b; }
step twice { BEGIN; UPDATE ibi SET a = 7919 WHERE a = 200002; CREATE UNIQUE INDEX ibi_a ON ibi (a); }
step desc  { BEGIN; UPDATE ibi SET a = 7919 WHERE a = 200002; CREATE UNIQUE INDEX ibi_a ON ibi (a DESC, b); SELECT a, b FROM ibi WHERE a IN (7919, 200001) ORDER BY a, b; }
step nulls { BEGIN; UPDATE ibi SET a = NULL WHERE a > 200000; CREATE UNIQUE INDEX ibi_a ON ibi (a); SELECT count(*) FROM ibi WHERE a IS NULL; }
step dead  { BEGIN; UPDATE ibi SET t = 'new' WHERE a % 50 = 0; DELETE FROM ibi WHERE a % 50 = 1; CREATE UNIQUE INDEX ibi_a ON ibi (a); SELECT count(*), sum(a) FROM ibi WHERE a BETWEEN 1 AND 99000; }
step end   { ROLLBACK; }

permutation one build twice end desc end nulls end dead end
permutation less build twice end desc end nulls end dead end
permutation many build twice end desc end nulls end dead end
permutation mixed build twice end desc end nulls end dead end
permutation spill build twice end desc end nulls end dead end
