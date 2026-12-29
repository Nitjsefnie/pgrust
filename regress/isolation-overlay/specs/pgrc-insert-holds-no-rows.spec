# An INSERT and an UPDATE of a column-store table hold no memory for the rows they have written: the session's contexts are
# as large at the last row as at an early one (they grew by each row's texts before).

setup { CREATE FUNCTION pih_held() RETURNS bigint LANGUAGE plpgsql VOLATILE AS $$ BEGIN RETURN (SELECT sum(used_bytes) FROM pg_backend_memory_contexts); END $$; }
setup { CREATE TABLE pih (i int, t text, held bigint) USING pgrcolumnar; }
teardown { DROP TABLE pih; DROP FUNCTION pih_held(); }

session s1
step insert    { INSERT INTO pih SELECT i, repeat('x', 500), CASE WHEN i % 10000 = 0 THEN pih_held() END FROM generate_series(1, 40000) i; }
step update    { UPDATE pih SET t = t || 'y', held = CASE WHEN i % 10000 = 0 THEN pih_held() END; }
step held      { SELECT count(held), max(held) - min(held) < 2000000 AS steady FROM pih; }

permutation insert held update held
