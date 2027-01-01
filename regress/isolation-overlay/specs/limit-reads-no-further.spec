# The rows an index walk reads under a LIMIT, where a row lock or a join that matches each row once at most stands
# between them and no row is dropped: as many as PostgreSQL reads, none ahead. A row read ahead is a heap visit, and
# in a serializable transaction a lock that can fail another one.
setup
{
  create table lr(id int primary key, k int, pad text);
  insert into lr select g, g % 7, repeat('x', 50) from generate_series(1, 5000) g;
  create table lk(id int primary key, w int);
  insert into lk select g, g from generate_series(1, 5000) g;
  create function rd(q text) returns bigint language plpgsql as $$
  declare a bigint; b bigint;
  begin
    select idx_tup_fetch into a from pg_stat_xact_user_tables where relname = 'lr';
    execute q;
    select idx_tup_fetch into b from pg_stat_xact_user_tables where relname = 'lr';
    return b - a;
  end $$;
}
setup { vacuum analyze lr, lk; }
teardown { drop function rd(text); drop table lr, lk; }

session s1
setup { set enable_seqscan = off; set enable_bitmapscan = off; set enable_sort = off; set max_parallel_workers_per_gather = 0; set enable_hashjoin = off; set enable_mergejoin = off; set enable_nestloop = off; }
step lock { select rd('select * from lr order by id desc limit 10 for update'), rd('select * from lr where k = 3 order by id limit 10 for update skip locked'); }
step nest { set enable_nestloop = on; }
step merge { set enable_mergejoin = on; }
step hash { set enable_hashjoin = on; }
step joins {
  select rd('select lr.* from lr join lk using (id) order by lr.id limit 10') as inner_join,
         rd('select lr.*, w from lr left join lk using (id) order by lr.id limit 10 offset 3') as left_join,
         rd('select * from lr where exists (select from lk where lk.id = lr.id) order by id limit 10') as semi,
         rd('select * from lr where not exists (select from lk where lk.id = -lr.id) order by id limit 10') as anti;
}
step generic { set plan_cache_mode = force_generic_plan; deallocate all; prepare p(int) as select lr.*, w from lr left join lk using (id) order by lr.id limit $1; }
step execute { select rd('execute p(10)'); }
step cursor { begin; declare c cursor for select lr.*, w from lr left join lk using (id) order by lr.id; }
step fetch { select rd('fetch 10 from c'), rd('fetch 5 from c'); }
step commit { commit; }

permutation lock
permutation nest joins generic execute cursor fetch commit
permutation merge joins generic execute
permutation hash joins generic execute
