# A session's memory does not grow with the statements it ran: the parameter values a PL/pgSQL function's statement
# computed, and the plan nodes of a statement admitted anew at each EXECUTE, go with their execution (PostgreSQL's
# per-query contexts).

setup
{
 CREATE FUNCTION shn_held() RETURNS bigint LANGUAGE plpgsql VOLATILE AS $$ BEGIN RETURN (SELECT sum(used_bytes) FROM pg_backend_memory_contexts WHERE name NOT LIKE 'Local%Buffer%'); END $$;
 CREATE FUNCTION shn_key(p text) RETURNS int LANGUAGE plpgsql AS $$ DECLARE r int; BEGIN SELECT a INTO r FROM shn WHERE c = lower(p) || repeat('y', 10000); RETURN r; END $$;
 CREATE FUNCTION shn_execute(q text, n int) RETURNS void LANGUAGE plpgsql AS $$ BEGIN FOR i IN 1..n LOOP EXECUTE format(q, array_to_string(array_fill('b'::text, ARRAY[1 + i % 40]), '+')); END LOOP; END $$;
 CREATE FUNCTION shn_grown(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE h bigint; BEGIN EXECUTE q; h := shn_held(); EXECUTE q; EXECUTE q; h := shn_held() - h; RETURN CASE WHEN h < 100000 THEN 'held steady' ELSE 'grew by ' || h END; END $$;
}

teardown
{
 DROP FUNCTION shn_held(), shn_key(text), shn_execute(text, int), shn_grown(text);
}

session s
setup
{
 SET plan_cache_mode = force_generic_plan;
 SET enable_seqscan = off;
 CREATE TEMP TABLE shn (a int PRIMARY KEY, b int, c text);
 INSERT INTO shn SELECT g, g, 'x' || g FROM generate_series(1, 100) g;
 CREATE INDEX ON shn (c);
}
step key { SELECT shn_grown('SELECT count(shn_key(''X'' || g)) FROM generate_series(1, 200) g'); }
step update { SELECT shn_grown('SELECT shn_execute(''UPDATE shn SET b = a WHERE %s IS NOT NULL'', 100)'); }
step merge { SELECT shn_grown('SELECT shn_execute(''MERGE INTO shn t USING (SELECT a AS k FROM shn WHERE %s IS NOT NULL) s ON t.a = s.k WHEN MATCHED THEN UPDATE SET b = s.k'', 100)'); }
step sets { SELECT shn_grown('SELECT shn_execute(''SELECT a, sum(b), count(DISTINCT c) FROM shn WHERE %s > 5 GROUP BY GROUPING SETS ((a), (b), (a, b))'', 100)'); }

permutation key update merge sets
