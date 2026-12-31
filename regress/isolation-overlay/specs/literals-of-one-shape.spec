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

session s2
setup { set timezone = 'UTC'; set datestyle = 'ISO'; }
step bin2 { select date_bin('7 days', ts, timestamp '2001-01-03') from ls_t where o < 3; }

permutation add add2 mul par hav del
permutation bin bin2 bind binw binp bini binf
permutation arr num whr ok null
