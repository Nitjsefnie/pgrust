# WHERE CURRENT OF over a cursor with a correlated subquery names the row of the table the statement scans, as with
# PostgreSQL's plan of it (a scan with a subplan), also where this planner makes a join of the subquery: with and without
# a stored cursor, a condition on the subquery, a moved cursor, and a table that is not the scanned one. Over a sort
# neither names a row.

setup
{
  create table cnr(a int primary key, b int, note text default '');
  create table cnr_of(a int, b int);
  insert into cnr select g, g % 7 from generate_series(1, 200) g;
  insert into cnr_of select g % 90, g from generate_series(1, 400) g;
  analyze cnr; analyze cnr_of;
  create function cnr_walk() returns void language plpgsql as $$
  declare c cursor for select a, (select count(*) from cnr_of o where o.a = cnr.a) n from cnr; r record;
  begin
    for r in c loop
      if r.a % 50 = 0 then update cnr set note = 'n' || r.n where current of c; end if;
    end loop;
  end $$;
}

teardown { drop function cnr_walk(); drop table cnr, cnr_of; }

session s
step count { begin; declare k cursor for select a, (select count(*) from cnr_of o where o.a = cnr.a) from cnr; }
step scroll { begin; declare k scroll cursor for select a, (select count(*) from cnr_of o where o.a = cnr.a) from cnr; }
step no { begin; declare k no scroll cursor for select a, (select count(*) from cnr_of o where o.a = cnr.a) from cnr; }
step two { begin; declare k cursor for select a, (select sum(b) from cnr_of o where o.a = cnr.a) from cnr where a > 5 and (select max(b) from cnr_of o where o.a = cnr.b) > 4; }
step lim { begin; declare k cursor for select a, (select sum(b) from cnr_of o where o.a = cnr.a) from cnr limit 50; }
step sort { begin; declare k cursor for select a, (select sum(b) from cnr_of o where o.a = cnr.a) from cnr order by b, a; }
step three { fetch 3 from k; }
step prior { fetch prior from k; }
step upd { update cnr set note = 'named' where current of k returning a, b; }
step del { delete from cnr where current of k returning a, b; }
step other { update cnr_of set b = 0 where current of k; }
step seen { select a, note from cnr where note <> '' order by a; }
step end { move forward all in k; }
step walk { begin; select cnr_walk(); }
step done { rollback; }

permutation count upd done
permutation count three upd prior del seen done
permutation count three other done
permutation count end upd done
permutation scroll three prior upd seen done
permutation no three upd seen done
permutation two three upd seen done
permutation lim three del done
permutation sort three upd done
permutation walk seen done
