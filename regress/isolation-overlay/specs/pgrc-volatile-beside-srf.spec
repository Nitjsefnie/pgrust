# A volatile function in the select list beside a set-returning function, or below one in FROM, over a column-store table: refused before (the
# program read a column where it had not been read yet). The sequence counts the calls: one for each row out and one for
# each row in. The entries that can raise beside them are evaluated in PostgreSQL's order.

setup { CREATE SEQUENCE pvs_calls; CREATE FUNCTION pvs_v(i int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN PERFORM nextval('pvs_calls'); RETURN i; END $$; }
setup { CREATE FUNCTION pvs_set(i int) RETURNS SETOF int LANGUAGE plpgsql STABLE AS $$ BEGIN IF i = 77 THEN RAISE EXCEPTION 'seventy seven'; END IF; RETURN NEXT i; RETURN NEXT i * 2; END $$; }
setup { CREATE TABLE pvs (i int, a int[], b bigint) USING pgrcolumnar; INSERT INTO pvs SELECT i, ARRAY[i, i + 1], i FROM generate_series(1, 3000) i; INSERT INTO pvs VALUES (3001, NULL, 0), (3002, ARRAY[]::int[], 1), (0, ARRAY[7, 8, 9], 0); }
teardown { DROP TABLE pvs; DROP FUNCTION pvs_v(int), pvs_set(int); DROP SEQUENCE pvs_calls; }

session s1
step one       { SELECT count(*), sum(v), sum(u) FROM (SELECT pvs_v(i) v, unnest(a) u FROM pvs) x; }
step two       { SELECT count(*), sum(v), sum(u), sum(w), sum(z) FROM (SELECT pvs_v(i) v, unnest(a) u, unnest(a) w, i + 1 z FROM pvs) x; }
step raising   { SELECT count(*), sum(v), sum(d), sum(u) FROM (SELECT pvs_v(i) v, 10 / b d, unnest(a) u FROM pvs WHERE b > 0) x; }
step arrays    { SELECT count(*), sum(v), sum(u) FROM (SELECT pvs_v(i) v, unnest(ARRAY[i, b]) u FROM pvs) x; }
step lateral   { SELECT count(*), sum(v), sum(j), sum(k), sum(u) FROM (SELECT pvs_v(i) v, i j, i + 1 k, a FROM pvs) x, LATERAL unnest(x.a) u; }
step rows      { SELECT pvs_v(i), unnest(a) FROM pvs WHERE i IN (0, 4, 3001, 3002) ORDER BY 2; }
step set       { SELECT count(*), sum(v), sum(u) FROM (SELECT pvs_v(i) v, pvs_set(i) u FROM pvs WHERE i < 70) x; }
step setfails  { SELECT pvs_v(i), pvs_set(i) FROM pvs WHERE i = 77; }
step zero      { SELECT pvs_v(i), 10 / b, unnest(a) FROM pvs WHERE i = 0; }
step zeronone  { SELECT pvs_v(i), 10 / b, unnest(a) FROM pvs WHERE i = 3001; }
step calls     { SELECT nextval('pvs_calls') - 1 AS calls; SELECT setval('pvs_calls', 1, false); }

permutation one calls two calls raising calls arrays calls lateral calls rows calls set calls setfails calls zero calls zeronone calls
