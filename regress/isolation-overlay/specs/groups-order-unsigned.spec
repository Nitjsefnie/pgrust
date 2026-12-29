# Groups ordered by a key whose eight bytes have no sign (xid8, pg_lsn): a value from 2^63 up sorts above the others,
# in a full sort, under a LIMIT, through DISTINCT, DISTINCT ON and UNION, ascending and descending, NULLs either way.

setup
{
  create table guo as select i id, (case i % 4 when 0 then '1' when 1 then '9223372036854775808' when 2 then '3' else '18446744073709551615' end)::xid8 x,
      (case i % 4 when 0 then '0/1' when 1 then '80000000/0' when 2 then null else 'FFFFFFFF/FFFFFFFF' end)::pg_lsn l
    from generate_series(1, 40) i;
}

teardown
{
  drop table guo;
}

session s
step up { select x, count(*) from guo group by x order by x; }
step down { select x, count(*) from guo group by x order by x desc; }
step top { select x, count(*) from guo group by x order by x desc limit 1; }
step lsn { select l, count(*) from guo group by l order by l desc nulls last; }
step lsnup { select l, count(*) from guo group by l order by l nulls first limit 3; }
step two { select x, l, sum(id) from guo group by x, l order by l, x desc; }
step sets { select x, l, count(*) from guo group by grouping sets ((x), (l)) order by x, l; }
step dist { select distinct x, l from guo order by x desc, l; }
step on { select distinct on (x) x, n from (select x, id % 2 n, count(*) from guo group by 1, 2) o order by x desc, n; }
step union { select x from guo union select '5'::xid8 order by x desc; }

permutation up down top lsn lsnup two sets dist on union
