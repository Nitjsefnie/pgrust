# An expression of a PL/pgSQL function that failed once: its later failures in the transaction name the expression in their
# context and its later results set ROW_COUNT, as in PostgreSQL, and it follows a new search path, operator and function.

setup
{
  CREATE SCHEMA pea; CREATE SCHEMA pea2; SET search_path = pea;
  CREATE TABLE n (a int);
  CREATE FUNCTION fails(k int) RETURNS void LANGUAGE plpgsql AS $$
  DECLARE v int; c text; r int; s numeric := 0; x record;
  BEGIN
    FOR i IN -k..k LOOP
      INSERT INTO n SELECT 1 FROM generate_series(1, 3);
      IF i = 1 THEN PERFORM set_config('search_path', 'pg_catalog,pea', true); END IF;
      BEGIN v := 10 / i; GET DIAGNOSTICS r = ROW_COUNT; RAISE NOTICE 'i % v % rows %', i, v, r;
      EXCEPTION WHEN division_by_zero THEN GET STACKED DIAGNOSTICS c = PG_EXCEPTION_CONTEXT; RAISE NOTICE 'i % %', i, c; END;
      BEGIN s := s + 1.5 / (i % 2);
      EXCEPTION WHEN division_by_zero THEN GET STACKED DIAGNOSTICS c = PG_EXCEPTION_CONTEXT; RAISE NOTICE 'i % %', i, c; END;
      SELECT i AS a, i * 1.5 AS b INTO x;
      IF x.b > 1 AND x.a IS NOT NULL THEN s := s + x.b; END IF;
    END LOOP;
    RAISE NOTICE '%', s;
  END $$;
  CREATE OPERATOR pea2.+ (leftarg = int, rightarg = int, function = pg_catalog.int4mi);
  CREATE FUNCTION pea2.f(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'select $1 * 100';
  CREATE FUNCTION follows() RETURNS void LANGUAGE plpgsql AS $$
  DECLARE v int := 50; w int;
  BEGIN
    FOR i IN 1..6 LOOP
      IF i = 4 THEN SET LOCAL search_path = pea2, pg_catalog, pea; END IF;
      IF i = 5 THEN CREATE OR REPLACE FUNCTION pea2.f(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'select $1 * 1000'; END IF;
      v := v + i; w := pea2.f(i);
      RAISE NOTICE '% %', v, w;
    END LOOP;
  END $$;
}

teardown { DROP SCHEMA pea, pea2 CASCADE; }

session s1
setup        { SET search_path = pea; }
step fails   { SELECT fails(3); }
step begin   { BEGIN; }
step twice   { SELECT fails(1), fails(1); }
step commit  { COMMIT; }
step follows { SELECT follows(); }

permutation fails begin twice fails commit fails follows
