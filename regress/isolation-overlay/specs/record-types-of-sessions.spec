# A record names its row type by a number of its session: two sessions with one image of two row types each compare by
# their own, and so do two statements of one shape, whose rows agree on their columns or not.

setup { select 1; }

session s1
step i { select distinct x from (select row(0::int4) x union all select row((-2147483648)::int4)) s;
  select distinct on (x) 1 from (select row(0::int4) x union all select row((-2147483648)::int4)) s;
  select count(*) from (select row(0::int4) x union all select row((-2147483648)::int4)) s group by x;
  select row(0::int4) intersect select row((-2147483648)::int4);
  select row(0::int4) except select row((-2147483648)::int4); }

session s2
step f { select distinct x from (select row(0::float4) x union all select row('-0'::float4)) s;
  select distinct on (x) 1 from (select row(0::float4) x union all select row('-0'::float4)) s;
  select count(*) from (select row(0::float4) x union all select row('-0'::float4)) s group by x;
  select row(0::float4) intersect select row('-0'::float4);
  select row(0::float4) except select row('-0'::float4); }

session s3
step m { do $$ begin perform x from (values (row(16, 2)), (row(30, 9999999999))) v(x) union select x from (values (row(9999999999, 21)), (row(32, 10))) v(x); exception when datatype_mismatch then raise notice 'dissimilar'; end $$; }
step b { select x from (values (row('10'::varbit)), (row('11'::varbit))) v(x) union select x from (values (row('00'::varbit)), (row('01'::varbit))) v(x); }

permutation i f m b
