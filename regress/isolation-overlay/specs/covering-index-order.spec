# The INCLUDE columns of an index stand in no order: rows read through it are sorted by them where a statement asks. A DISTINCT
# aggregate over a join estimated at millions of groups answers in the memory its few rows need.

setup
{
  create table co_t (id int primary key, a int, b int, n text);
  insert into co_t select g, g % 40, (g * 7919) % 1000, repeat('n', 80) from generate_series(1, 4000) g;
  create index co_i on co_t (a) include (b);
  create table co_g as select g id, g % 7 a from generate_series(1, 700) g;
}
setup { vacuum analyze co_t; }
setup { analyze co_g; }

teardown
{
  drop table co_t, co_g;
}

session s1
setup { set enable_seqscan = off; set enable_bitmapscan = off; }
step ord { select md5(string_agg(a || ',' || b, ' ')) from (select a, b from co_t order by a, b) s; select a, b from co_t order by a, b limit 5; }
step desc { select md5(string_agg(a || ',' || b, ' ')) from (select a, b from co_t where a < 9 order by a desc, b desc) s; }
step dist { select distinct on (a) a, b from co_t where a < 6 order by a, b; }
step win { select a, b, row_number() over w, lag(b) over w, sum(b) over (partition by a order by b rows unbounded preceding) from co_t where a < 2 and b < 300 window w as (partition by a order by b) order by 1, 2; }
step agg { select a, string_agg(b::text, ',' order by b) from co_t where a < 3 and b < 300 group by a order by a; }
step heap { set enable_indexonlyscan = off; select md5(string_agg(a || ',' || b, ' ')) from (select a, b from co_t order by a, b) s; reset enable_indexonlyscan; }
step grp { select a, b, count(*) from co_t where a < 2 and b < 200 group by a, b order by a, b; }

session s2
step wide { select x.id, y.id, z.id, count(distinct x.a) from co_g x, co_g y, co_g z where x.id + 0 < 3 and y.id + 0 < 3 and z.id + 0 < 3 group by 1, 2, 3 order by 1, 2, 3; }

permutation ord desc dist win agg heap grp wide
