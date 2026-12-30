# A statement of a PL/pgSQL function keeps its count of custom plans over an invalidation, as in PostgreSQL: the generic
# plan made after five of them, with an SQL function inlined, serves a role that may not call the function by itself.

setup
{
  CREATE ROLE ppk_role;
  CREATE SCHEMA ppk; GRANT USAGE ON SCHEMA ppk TO ppk_role; SET search_path = ppk;
  CREATE FUNCTION f(int) RETURNS int LANGUAGE sql STABLE AS 'select $1 + 1';
  REVOKE EXECUTE ON FUNCTION f(int) FROM public;
  CREATE FUNCTION runs(acts text[]) RETURNS text LANGUAGE plpgsql AS $$
  DECLARE o text := ''; x int := 0; a text;
  BEGIN
    FOREACH a IN ARRAY acts LOOP
      BEGIN SELECT f(x) INTO x; o := o || x || ' '; EXCEPTION WHEN insufficient_privilege THEN o := o || 'refused '; WHEN undefined_function THEN o := o || 'gone '; END;
      IF a <> '' THEN EXECUTE a; END IF;
    END LOOP;
    RETURN o;
  END $$;
  GRANT EXECUTE ON FUNCTION runs(text[]) TO ppk_role;
}

teardown { DROP SCHEMA ppk CASCADE; DROP ROLE ppk_role; }

session s1
setup        { SET search_path = ppk; BEGIN; }
step early   { SELECT runs(ARRAY['', 'set local role ppk_role', '', '']); }
step kept    { SELECT runs(ARRAY['', '', '', '', '', 'set local role ppk_role', '', '']); }
step revoked { SELECT runs(ARRAY['', '', '', '', 'revoke execute on function f(int) from public', '', 'set local role ppk_role', '', '']); }
step changed { SELECT runs(ARRAY['', '', '', '', '', 'alter function f(int) cost 3', '', 'set local role ppk_role', '', '']); }
step table   { SELECT runs(ARRAY['', '', '', 'create temp table ppk_t (a int)', '', '', 'set local role ppk_role', '', '']); }
step later   { SELECT runs(ARRAY['', '', 'create temp table ppk_t (a int)', '', 'set local role ppk_role', '', '']); }
step made    { SELECT runs(ARRAY['', '', '', '', '', 'alter function f(int) cost 3', 'set local role ppk_role', '', '']); }
step failed  { SELECT runs(ARRAY['', '', '', '', '', '', 'alter function f(int) rename to f9', 'alter function f9(int) rename to f', '', 'set local role ppk_role', '', '']); }
teardown     { ROLLBACK; }

permutation early
permutation kept
permutation revoked
permutation changed
permutation table
permutation made
permutation later
permutation failed
