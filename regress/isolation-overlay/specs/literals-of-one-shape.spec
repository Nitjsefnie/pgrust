# Statements that differ in a literal alone share a compiled program: none answers with an earlier one's literal. An error in
# a DISTINCT aggregate over a column store's groups is the statement's error, as is one a row executor meets again.

setup
{
  create table ls_t (o int, a int, s smallint, b bigint, d date, ts timestamp, tz timestamptz);
  insert into ls_t select g, g, g, g, '2024-01-01'::date + g, '2024-01-01'::timestamp + g * interval '7 h', '2024-01-01 00:00+00'::timestamptz + g * interval '7 h' from generate_series(1, 80) g;
  analyze ls_t;
  create table ls_c (a int, ar text[], d date, n int) using pgrcolumnar;
  insert into ls_c select g % 5, case when g % 9 > 0 then array[g::text] end, '2024-01-01'::date + g, g from generate_series(1, 100) g;
  analyze ls_c;
}

teardown
{
  drop table ls_t, ls_c;
}

session s1
setup { set timezone = 'UTC'; set datestyle = 'ISO'; }
step add { select o from ls_t where 0 + b = 12; select o from ls_t where 8 + b = 12; select o from ls_t where 3 + b = 12; }
step add2 { select o from ls_t where 0::int2 + b = 12; select o from ls_t where 8::int2 + b = 12; select o from ls_t where 0::int2 + a = 12; select o from ls_t where 8::int2 + a = 12; }
step mul { select o from ls_t where 1 * b = 12; select o from ls_t where 4 * b = 12; select o from ls_t where 1::int2 * b = 12; select o from ls_t where 4::int2 * b = 12; }
step par { prepare p(int) as select count(*) from ls_t where $1 + b > 40; execute p(0); execute p(30); execute p(0); deallocate p; }
step hav { select count(*) from (select 1 from ls_t group by o % 3 having 0 + count(*) > 26) x; select count(*) from (select 1 from ls_t group by o % 3 having 1 + count(*) > 26) x; }
step del { begin; delete from ls_t where 0 + b = 70 returning o; delete from ls_t where 60 + b = 71 returning o; rollback; }
step bin { select date_bin('7 days', ts, timestamp '2001-01-01') from ls_t where o < 3; select date_bin('7 days', ts, timestamp '2001-01-04') from ls_t where o < 3; }
step bind { select date_bin('7 days', d, timestamp '2001-01-01') from ls_t where o < 3; select date_bin('7 days', d, timestamp '2001-01-04') from ls_t where o < 3; }
step binw { select count(*) from ls_t where date_bin('7 days', tz, timestamptz '2001-01-01 00:00+00') = '2024-01-08 00:00+00'; select count(*) from ls_t where date_bin('7 days', tz, timestamptz '2001-01-04 00:00+00') = '2024-01-08 00:00+00'; }
step binp { prepare q(timestamp) as select date_bin('3 days', ts, $1) from ls_t where o = 9; execute q('2001-01-01'); execute q('2001-01-02'); execute q('2001-01-03'); deallocate q; }
step bini { select date_bin('7 days', ts, timestamp 'infinity') from ls_t where o < 3; }
step binf { select date_bin('7 days', ts, timestamp '-infinity') from (values (timestamp 'infinity'), ('-infinity')) v(ts); }
step arr { select a, array_agg(distinct nullif(ar, array[]::text[])) from ls_c group by a; }
step num { select a, sum(distinct (n * 1e10)::numeric(12,2)) from ls_c group by a; }
step whr { select n % 3, sum(distinct n), count(distinct (n % 1 || 'x')::int) from ls_c group by 1; }
step ok { select a, count(distinct n), array_agg(distinct n % 3) from ls_c group by a order by a; }
step null { select a, array_agg(distinct array[n % 2]), count(distinct nullif(n % 4, 0)) from ls_c group by a order by a; }
step same { select o % 2, max(b * 5), max(b * 3), max(b * 3) from ls_t group by 1 order by 1; select max(b * 5), max(b * 3), max(b * 5) from ls_t; }
step same2 { select o % 2, max(b * 5), max(b * 3), max(b * 5) from ls_t group by 1 order by 1; select max(b * 5), max(b * 3), max(b * 3) from ls_t; }
step filt { select sum(b) filter (where o > 3), sum(b) filter (where o > 5), sum(b) filter (where o > 3) from ls_t; select sum(b) filter (where o > 3), sum(b) filter (where o > 5), sum(b) filter (where o > 5) from ls_t; }
step pct { select percentile_disc(0.2) within group (order by b), percentile_disc(0.7) within group (order by b), percentile_disc(0.2) within group (order by b) from ls_t; select percentile_disc(0.2) within group (order by b), percentile_disc(0.7) within group (order by b), percentile_disc(0.7) within group (order by b) from ls_t; }
step state { select round(stddev(b * 2), 3), round(variance(b * 2), 3) from ls_t; select round(stddev(b * 2), 3), round(variance(b * 5), 3) from ls_t; select avg(b + 1.5), sum(b + 1.5) from ls_t; select avg(b + 1.5), sum(b + 2.5) from ls_t; }
step regr { select regr_sxx(b, 3), regr_avgx(b, 3) from ls_t; select regr_sxx(b, 3), regr_avgx(b, 7) from ls_t; }
step arms { select * from (select o, 1 as t from ls_t union all select o, 1 from ls_t) x where t = 2 or o = 1 order by 1, 2; select * from (select o, 1 as t from ls_t union all select o, 4 from ls_t) x where t = 2 or o = 1 order by 1, 2; }
step wins { select sum(b + 5) over w, sum(b + 3) over w, sum(b + 5) over w from ls_t window w as (order by o) limit 2; select sum(b + 5) over w, sum(b + 3) over w, sum(b + 3) over w from ls_t window w as (order by o) limit 2; select sum(b + 5) over w, sum(b + 5) over w, sum(b + 3) over w from ls_t window w as (order by o) limit 2; }
step whens { select sum(case when o > 5 then b * 1.1 else 0 end), sum(case when o > 5 then b * 1.2 else 0 end) from ls_t; select sum(case when o > 5 then b * 1.1 else 0 end), sum(case when o > 50 then b * 1.2 else 0 end) from ls_t; }

session s2
setup { set timezone = 'UTC'; set datestyle = 'ISO'; }
step bin2 { select date_bin('7 days', ts, timestamp '2001-01-03') from ls_t where o < 3; }

permutation add add2 mul par hav del
permutation bin bin2 bind binw binp bini binf
permutation arr num whr ok null
permutation same same2 filt pct state regr arms wins whens
