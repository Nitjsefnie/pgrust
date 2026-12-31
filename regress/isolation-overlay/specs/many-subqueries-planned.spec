# A statement with more subqueries than the compiled engine takes runs by rows, planned once like one with fewer: no
# other plan has fewer of them.

setup
{
 CREATE FUNCTION msp_side(n int) RETURNS text LANGUAGE sql AS $$ SELECT 'SELECT ' || string_agg('(SELECT max(oid::int8) - max(oid::int8) + ' || i || ' FROM pg_am WHERE oid <> ' || i || ')', '+') FROM generate_series(1, n) i $$;
 CREATE FUNCTION msp_nested(n int) RETURNS text LANGUAGE sql AS $$ SELECT 'SELECT ' || repeat('(SELECT 1 + ', n) || '1' || repeat(')', n) $$;
 CREATE FUNCTION msp_answer(q text) RETURNS int8 LANGUAGE plpgsql AS $$ DECLARE r int8; BEGIN EXECUTE q INTO r; RETURN r; END $$;
 CREATE FUNCTION msp_memory(q text) RETURNS int8 LANGUAGE plpgsql AS $$ DECLARE r json; BEGIN EXECUTE 'EXPLAIN (MEMORY, FORMAT JSON) ' || q INTO r; RETURN r->0->'Planning'->>'Memory Used'; END $$;
}

teardown
{
 DROP FUNCTION msp_side(int), msp_nested(int), msp_answer(text), msp_memory(text);
}

session s
step answers { SELECT n, msp_answer(msp_side(n)) AS side, msp_answer(msp_nested(n)) AS nested FROM unnest(ARRAY[64, 65, 150]) n; }
step memory { SELECT msp_memory(msp_side(66)) < 3 * msp_memory(msp_side(62)) AS side, msp_memory(msp_nested(66)) < 3 * msp_memory(msp_nested(62)) AS nested; }

permutation answers memory
