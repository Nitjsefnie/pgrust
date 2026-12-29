# Sums, averages and variances that sort their own rows, by a DISTINCT or an ORDER BY of their own, in grouping sets:
# over numeric and floating-point columns, beside calls that read the order and calls that read none, with the
# planner's presorting and its hashed groups on and off.

setup
{
  create table srt as select i id, nullif(i % 7, 3) g, i % 3 h, (i % 50) / 8.0 p, (i % 50)::numeric(8,2) ps, i % 50 n, (i % 64) / 4.0::float8 f, 't' || i % 9 t,
      case when i % 700 = 0 then 1e308::float8 else i end big
    from generate_series(1, 3000) i;
  create table srw (h int, x float8);
}

teardown
{
  drop table srt, srw;
}

session s
step off { set enable_presorted_aggregate = off; set enable_hashagg = off; }
step distinct { select g, h, sum(distinct p), avg(distinct ps), sum(distinct f), stddev(distinct n) from srt group by rollup (g, h) order by g, h, 3; }
step ordered { select g, h, sum(f order by id), avg(f order by id desc), regr_slope(f, n order by id) from srt group by cube (g, h) order by g, h, 3; }
step beside { select h, sum(distinct p) filter (where n > 7), sum(f), max(t order by t), md5(string_agg(t, ',' order by id)) from srt group by grouping sets ((h), ()) order by h; }
step expression { select h, sum(p * ps order by p * 2), grouping(h) from srt group by rollup (h) order by h; }
step raises { select g, h, sum(big order by id) from srt group by rollup (g, h) order by g, h; }
step written { insert into srw select h, sum(distinct f) from srt group by rollup (h); select * from srw order by h; delete from srw; }

permutation distinct ordered beside expression raises written off distinct ordered beside expression raises written
