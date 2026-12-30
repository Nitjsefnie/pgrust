# A cursor over a correlated subquery scrolls without SCROLL, as PostgreSQL's plan of it (a scan with a subplan) does,
# also where this planner makes a join of the subquery. A cursor over an aggregate still does not.

setup
{
  create table csw(a int, b int);
  create table csw_of(a int, b int);
  insert into csw select g, g % 7 from generate_series(1, 200) g;
  insert into csw_of select g % 90, g from generate_series(1, 400) g;
  analyze csw; analyze csw_of;
  create function csw_walk(q text) returns text language plpgsql as $$
  declare c refcursor; x int; y bigint; s text := '';
  begin
    open c for execute q;
    fetch c into x, y; fetch c into x, y; s := s || x || ':' || y;
    fetch prior from c into x, y; return s || ' ' || x || ':' || y;
  end $$;
}

teardown { drop function csw_walk(text); drop table csw, csw_of; }

session s
step count { begin; declare k cursor for select a, (select count(*) from csw_of o where o.a = csw.a) from csw; }
step sum { begin; declare k cursor for select a, (select sum(b) from csw_of o where o.a = csw.a) from csw order by a limit 20; }
step join { begin; declare k cursor for select csw.a, o.b from csw join csw_of o using (a) order by a, b; }
step flat { begin; set local enable_sort = off; declare k cursor for select csw.a, count(*) from csw join csw_of o using (a) group by csw.a; }
step no { begin; declare k no scroll cursor for select a, (select count(*) from csw_of o where o.a = csw.a) from csw; }
step scrolls { select is_scrollable from pg_cursors; }
step read { fetch 4 from k; fetch backward 2 from k; fetch last from k; fetch prior from k; }
step pl { select csw_walk('select a, (select count(*) from csw_of o where o.a = csw.a) from csw'); }
step done { rollback; }

permutation count scrolls read done
permutation sum scrolls read done
permutation join scrolls read done
permutation flat scrolls done
permutation no scrolls done
permutation pl
