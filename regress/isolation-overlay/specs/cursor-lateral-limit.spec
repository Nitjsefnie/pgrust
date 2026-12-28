# A cursor read row by row over a LATERAL subquery with a LIMIT that holds a semi join, joined to one more table: a row the LIMIT let
# through is counted once however often the cursor stops inside it, so every row comes, as by one FETCH ALL.

setup
{
 CREATE TABLE cl_t (id int, g int);
 INSERT INTO cl_t SELECT i, i % 4 FROM generate_series(1, 9) i;
 CREATE TABLE cl_o (id int, g int);
 INSERT INTO cl_o SELECT i, i % 4 FROM generate_series(1, 20) i;
 CREATE FUNCTION cl_rows(q text) RETURNS int LANGUAGE plpgsql AS $$
 DECLARE c refcursor; r record; n int := 0;
 BEGIN OPEN c FOR EXECUTE q; LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; n := n + 1; END LOOP; RETURN n; END $$;
}
setup		{ ANALYZE cl_t; ANALYZE cl_o; }

teardown	{ DROP FUNCTION cl_rows(text); DROP TABLE cl_t, cl_o; }

session s1
setup		{ SET statement_timeout = '20s'; }
step inset	{ SELECT cl_rows('SELECT a.id, l.id, b.id FROM cl_t a, LATERAL (SELECT o.id FROM cl_o o WHERE o.g = a.g AND o.g IN (SELECT id FROM cl_o) LIMIT 2) l, cl_t b'); }
step ordered	{ SELECT cl_rows('SELECT a.id, l.id, b.id FROM cl_t a, LATERAL (SELECT o.id FROM cl_o o WHERE o.g = a.g AND o.g IN (SELECT id FROM cl_o) ORDER BY 1 LIMIT 1) l, cl_t b'); }
step offset	{ SELECT cl_rows('SELECT a.id, l.id, b.id FROM cl_t a, LATERAL (SELECT o.id FROM cl_o o WHERE o.g = a.g AND o.g IN (SELECT id FROM cl_o) LIMIT 2 OFFSET 1) l, cl_t b'); }

permutation inset
permutation ordered
permutation offset
