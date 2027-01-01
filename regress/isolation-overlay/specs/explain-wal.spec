# EXPLAIN (ANALYZE, WAL) shows what each write logged, at the node that wrote it and at the ones above.

setup
{
  create table ew_t (a int primary key, b int);
  create function ew(q text, batched bool default false) returns setof text language plpgsql as $$
  declare l text;
  begin
    perform count(*) from ew_t; -- sets the hint bits: after a checkpoint, setting them is logged
    for l in execute 'explain (analyze, wal, costs off, timing off, summary off, buffers off) ' || q loop
      l := regexp_replace(l, ' (fpi|bytes|buffers full)=\d+', '', 'g');
      -- rows written together share a record
      return next case when batched then regexp_replace(l, 'records=\d+', 'records=n') else l end;
    end loop;
  end $$;
}
setup { insert into ew_t select g, g from generate_series(1, 100) g; }
setup { vacuum (freeze, analyze) ew_t; }

teardown { drop function ew(text, bool); drop table ew_t; }

session s1
setup { set max_parallel_workers_per_gather = 0; }
step ins { select * from ew('insert into ew_t select g, g from generate_series(101, 150) g', true); }
step ret { select * from ew('with x as (insert into ew_t select g, g from generate_series(151, 160) g returning a) select count(*) from x'); }
step upd { select * from ew('update ew_t set b = b + 1 where a <= 10'); }
step del { select * from ew('delete from ew_t where a between 101 and 120'); }
step mer { select * from ew('merge into ew_t t using generate_series(121, 125) g on t.a = g when matched then delete'); }
step sel { select * from ew('select count(*) from ew_t where b < 0'); }

permutation ins ret upd del mer sel
