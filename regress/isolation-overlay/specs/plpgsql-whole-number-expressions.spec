# PL/pgSQL expressions over int and bigint variables at the edges of both types: overflow, division by zero, NULL, a
# condition that decides before its failing part, casts between the two, as in PostgreSQL.

setup
{
  CREATE FUNCTION edges(a int, b bigint) RETURNS SETOF text LANGUAGE plpgsql AS $$
  DECLARE i int; l bigint; t boolean; n numeric; m text;
  BEGIN
    BEGIN i := a + 1; RETURN NEXT 'a + 1: ' || coalesce(i::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'a + 1: ' || sqlerrm; END;
    BEGIN i := a * a - 1; RETURN NEXT 'a * a - 1: ' || coalesce(i::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'a * a - 1: ' || sqlerrm; END;
    BEGIN i := a / -1; RETURN NEXT 'a / -1: ' || coalesce(i::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'a / -1: ' || sqlerrm; END;
    BEGIN i := a % -1 + 5; RETURN NEXT 'a % -1 + 5: ' || coalesce(i::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'a % -1 + 5: ' || sqlerrm; END;
    BEGIN l := b * 3 + a; RETURN NEXT 'b * 3 + a: ' || coalesce(l::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'b * 3 + a: ' || sqlerrm; END;
    BEGIN l := b % -1 - 1; RETURN NEXT 'b % -1 - 1: ' || coalesce(l::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'b % -1 - 1: ' || sqlerrm; END;
    BEGIN l := b / a; RETURN NEXT 'b / a: ' || coalesce(l::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'b / a: ' || sqlerrm; END;
    BEGIN i := b::int - 1; RETURN NEXT 'b::int - 1: ' || coalesce(i::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'b::int - 1: ' || sqlerrm; END;
    BEGIN i := b + 1; RETURN NEXT 'int of b + 1: ' || coalesce(i::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'int of b + 1: ' || sqlerrm; END;
    BEGIN n := b - a; RETURN NEXT 'numeric of b - a: ' || coalesce(n::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'numeric of b - a: ' || sqlerrm; END;
    BEGIN t := a <> 0 AND b / a > 1; RETURN NEXT 'a <> 0 and b / a > 1: ' || coalesce(t::text, 'null'); EXCEPTION WHEN OTHERS THEN RETURN NEXT 'a <> 0 and b / a > 1: ' || sqlerrm; END;
    IF a < b OR NOT (a >= 0 AND b <= 7) THEN RETURN NEXT 'if: yes'; ELSE RETURN NEXT 'if: no'; END IF;
  END $$;
}

teardown { DROP FUNCTION edges; }

session s1
step small    { SELECT * FROM edges(7, 40); }
step equal    { SELECT * FROM edges(5, 5); }
step zero     { SELECT * FROM edges(0, -1); }
step most     { SELECT * FROM edges(2147483647, 9223372036854775807); }
step least    { SELECT * FROM edges(-2147483648, -9223372036854775808); }
step nulla    { SELECT * FROM edges(NULL, 3); }
step nullb    { SELECT * FROM edges(46341, NULL); }

permutation small equal zero most least nulla nullb
