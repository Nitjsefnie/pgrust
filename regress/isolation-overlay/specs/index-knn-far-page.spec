# A nearest-first walk under a LIMIT asks for no distance past the index page of its last row: one far point makes the
# distances of its page overflow, so the greatest count that each walk still answers says how far it read.

setup
{
  create table far (id int, p point);
  insert into far select g, point(g % 100, (g * 7) % 83) from generate_series(1, 2000) g;
  insert into far values (0, point(1.5e308, 1.5e308));
  create function reach(q point, most int) returns int language plpgsql as $$
  declare s float8; c int;
  begin
    for k in 1..most loop
      begin
        select sum(p[0]) into s from (select p from far where p[0]::int % 9 = 4 order by p <-> q limit k) x;
        c := k;
      exception when numeric_value_out_of_range then return c;
      end;
    end loop;
    return c;
  end $$;
}

teardown
{
  drop function reach(point, int);
  drop table far;
}

session s1
setup { set enable_seqscan = off; set enable_sort = off; set enable_bitmapscan = off; }
step gist { create index far_i on far using gist (p); }
step spgist { drop index far_i; create index far_i on far using spgist (p); }
step vacuum { vacuum analyze far; }
step reach { select reach('(99,2)', 40), reach('(120,2)', 40), reach('(70,40)', 40), reach('(3,90)', 160); }
step inside { select count(*), sum(p[0]) from far where p <@ box '(20,20),(60,70)'; select sum(n), sum(s) from generate_series(1, 9) k cross join lateral (select count(*) n, sum(p[1]) s from (select p from far where p <@ box(point(k * 5, k), point(k * 9, k * 8)) offset k) x) y; }

permutation gist vacuum reach inside spgist vacuum reach inside
