# The error a function raises for a row reaches the PL/pgSQL block that ran the query, as the function raised it, where the
# query also has a subquery, a sort or a WITH query to run first.

setup
{
  CREATE TABLE epr_t (id int, g int);
  INSERT INTO epr_t SELECT i, i % 5 FROM generate_series(1, 60) i;
  CREATE FUNCTION epr_chk(i int) RETURNS int LANGUAGE plpgsql AS $$
  BEGIN
    IF i = 40 THEN RAISE EXCEPTION 'item % is not allowed', i USING errcode = 'P0077'; END IF;
    RETURN i;
  END $$;
  ANALYZE epr_t;
}

teardown
{
  DROP TABLE epr_t;
  DROP FUNCTION epr_chk(int);
}

session s1
step perform { DO $$ BEGIN PERFORM epr_chk(id) FROM epr_t WHERE g <= (SELECT max(g) FROM epr_t); END $$; }
step sorted  { DO $$ BEGIN PERFORM epr_chk(id) FROM (SELECT id FROM epr_t ORDER BY g, id) x; END $$; }
step caught  { DO $$ BEGIN PERFORM epr_chk(id) FROM epr_t WHERE g <= (SELECT max(g) FROM epr_t); EXCEPTION WHEN SQLSTATE 'P0077' THEN RAISE NOTICE 'caught %', sqlerrm; END $$; }
step execute { DO $$ BEGIN EXECUTE 'WITH w AS MATERIALIZED (SELECT max(g) m FROM epr_t) SELECT epr_chk(id) FROM epr_t, w WHERE g <= m'; EXCEPTION WHEN SQLSTATE 'P0077' THEN RAISE NOTICE 'caught %', sqlerrm; END $$; }

permutation perform sorted caught execute
