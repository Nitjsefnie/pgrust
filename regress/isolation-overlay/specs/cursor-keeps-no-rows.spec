# A cursor scrollable only by default keeps none of the rows it was read forward over (no temporary file may be written
# here), and read backward it returns those same rows, whatever has been written to the table since. The
# table stays in use to the cursor's end, also where all its rows were read twice.

setup
{
  create table ckn(a int primary key, b text);
  insert into ckn select g, repeat(md5(g::text), 4) from generate_series(1, 20000) g;
  create function ckn_walk() returns bigint language plpgsql as $$
  declare c cursor for select a, b from ckn; x int; y text; s bigint := 0;
  begin
    open c;
    loop fetch c into x, y; exit when not found; s := s + x + length(y); end loop;
    close c;
    return s;
  end $$;
}

teardown { drop function ckn_walk(); drop table ckn; }

session s
setup { set work_mem = '64kB'; set temp_file_limit = 0; }
step walk { select ckn_walk(); }
step open { begin; declare k cursor for select a, left(b, 4) as b from ckn; }
step index { set enable_seqscan = off; begin; declare k cursor for select a, left(b, 4) as b from ckn where a > 100; }
step far { move 15000 in k; fetch 2 from k; }
step few { fetch 3 from k; }
step write { update ckn set b = 'new' where a % 2 = 0; insert into ckn select g, 'more' from generate_series(20001, 20050) g; delete from ckn where a = 102; }
step current { update ckn set b = 'here' where current of k returning a, b; }
step back { fetch prior from k; fetch backward 5 from k; fetch 4 from k; }
step again { move absolute 0 in k; fetch 2 from k; }
step last { reset temp_file_limit; fetch last from k; fetch backward 2 from k; fetch absolute 3 from k; fetch 0 from k; }
step end { reset temp_file_limit; move all in k; fetch prior from k; fetch next from k; fetch next from k; fetch prior from k; }
step change { truncate ckn; }
step save { savepoint p; }
step undo { rollback to p; }
step done { rollback; }
teardown { reset enable_seqscan; reset work_mem; reset temp_file_limit; }

session o
step delete { delete from ckn where a between 101 and 110; }
step vacuum { vacuum ckn; }

permutation walk
permutation open far current again current done
permutation index far current again few done
permutation open few write back current done
permutation index few delete vacuum back current done
permutation open few last done
permutation index few save write end undo back done
permutation open end change done
permutation index few change done
