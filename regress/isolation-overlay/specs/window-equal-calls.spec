# Equal window function calls share one computation, seen by what a transition function reports; a call with a volatile
# function in it is made each time. By rows (`rows`) as compiled.

setup
{
  create function we_s(int, int) returns int stable language plpgsql as $$ begin raise notice 's % %', $1, $2; return $1 + $2; end $$;
  create function we_v(int) returns int volatile language plpgsql as $$ begin raise notice 'v %', $1; return $1; end $$;
  create aggregate we_a(int) (sfunc = we_s, stype = int, initcond = '0');
}

teardown { drop aggregate we_a(int); drop function we_s(int, int); drop function we_v(int); }

session s1
step rows { set pgrust.gravity_admit = 'shape'; }
step running { select we_a(g) over w, we_a(g) over w + 1, we_a(g + 0) over w from generate_series(1, 2) g window w as (order by g); }
step frame { select we_a(g) over w, we_a(g) over w, row_number() over w, row_number() over w from generate_series(1, 2) g window w as (order by g rows between 1 preceding and 1 following); }
step volatile { select we_a(we_v(g)) over w, we_a(we_v(g)) over w from generate_series(1, 2) g window w as (order by g); }

permutation running frame volatile
permutation rows running frame volatile
