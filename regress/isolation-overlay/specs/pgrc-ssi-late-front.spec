# Under SERIALIZABLE a plan kept from before reads a column table that lies all in parts, while another session writes a row to it: s2 stops where it looks for
# rows outside the parts (s3 holds a companion table), and the row comes in after that look. One of the two transactions has to fail: each read what the other wrote.
# The expected output is this server's own: PostgreSQL has nothing to stop at, there s2 fails when it commits.

setup
{
 CREATE TABLE lf_c (id int, v int) USING pgrcolumnar;
 INSERT INTO lf_c SELECT i, i FROM generate_series(1, 300) i;
 CREATE TABLE lf_d (a int);
 CREATE FUNCTION lf_hold() RETURNS void LANGUAGE plpgsql AS $$ DECLARE r regclass; BEGIN
  FOR r IN SELECT oid FROM pg_class WHERE relname LIKE 'pgrc_tomb%' || 'lf_c'::regclass::oid || '%' AND relkind IN ('r', 't') LOOP
   EXECUTE format('LOCK TABLE %s IN ACCESS EXCLUSIVE MODE', r); END LOOP; END $$;
}
setup		{ VACUUM lf_c; }
teardown	{ DROP TABLE lf_c, lf_d; DROP FUNCTION lf_hold(); }

session s1
step b1		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM lf_d; }
step one	{ INSERT INTO lf_c VALUES (5000, 0); }
step many	{ INSERT INTO lf_c SELECT 5000, i FROM generate_series(1, 3) i; }
step c1		{ COMMIT; }

session s2
setup		{ DEALLOCATE ALL; SET plan_cache_mode = force_generic_plan; PREPARE cnt AS SELECT count(*) FROM lf_c; PREPARE has AS SELECT 1 FROM lf_d d WHERE EXISTS (SELECT FROM lf_c WHERE id = 5000); }
step warm	{ EXECUTE cnt; EXECUTE has; }
step b2		{ BEGIN ISOLATION LEVEL SERIALIZABLE; INSERT INTO lf_d VALUES (1); }
step cnt	{ EXECUTE cnt; }
step has	{ EXECUTE has; }
step c2		{ COMMIT; }

session s3
step hold	{ BEGIN; SELECT lf_hold(); }
step go		{ COMMIT; }
step left	{ SELECT (SELECT count(*) FROM lf_c) AS c, (SELECT count(*) FROM lf_d) AS d; }

permutation warm b2 b1 hold cnt one c1 go c2 left
permutation warm b2 b1 hold has one c1 go c2 left
permutation warm b2 b1 hold cnt many c1 go c2 left
