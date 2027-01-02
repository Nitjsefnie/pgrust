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
setup { create table ew_u (a int, b int); }

teardown { drop function ew(text, bool); drop table ew_t, ew_u; }

session s1
setup { set max_parallel_workers_per_gather = 0; set random_page_cost = 4; }
step ins { select * from ew('insert into ew_t select g, g from generate_series(101, 150) g', true); }
step ret { select * from ew('with x as (insert into ew_t select g, g from generate_series(151, 160) g returning a) select count(*) from x'); }
step upd { select * from ew('update ew_t set b = b + 1 where a <= 10'); }
step del { select * from ew('delete from ew_t where a between 101 and 120'); }
step mer { select * from ew('merge into ew_t t using generate_series(121, 125) g on t.a = g when matched then delete'); }
step sel { select * from ew('select count(*) from ew_t where b < 0'); }
# two writes in a statement, which may share a pipeline: each has its own records
step noidx { set enable_indexscan = off; set enable_bitmapscan = off; }
step two { select * from ew('with q as (delete from ew_t where a between 11 and 15 returning *) insert into ew_u select a, b from q where a > 13'); }
step twoscans { select * from ew('with q as (insert into ew_u select g, g from generate_series(1, 7) g returning a), r as (delete from ew_t where a between 21 and 23 returning a) select count(*) from q, r'); }
step unread { select * from ew('with q as (delete from ew_t where a between 31 and 34) insert into ew_u values (1, 1)'); }
step unread2 { select * from ew('with q as (delete from ew_t where a between 41 and 44), r as (insert into ew_u values (1, 1), (2, 2)) select 1'); }
step above { select * from ew('with q as (update ew_t set b = 0 where a between 51 and 53 returning a), r as (insert into ew_u select a, 1 from q returning a) select * from (select a from r order by a limit 10) s where a > 0'); }

permutation ins ret upd del mer sel noidx two twoscans unread unread2 above
