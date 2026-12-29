# A sum, an average or an extreme of numeric values with no declared scale, with an ORDER BY of its own over another
# numeric column: the order cannot change the answer, so the call folds its rows as they come and is given its own
# value alone, beside a call that does read the order, and with the planner's presorting on and off.

setup
{
  create table son as select i id, i % 3 g, (i % 50) / 8.0 p, case when i % 3 > 0 then (i % 13) / 4.0 end q, 'k' || i % 11 t
    from generate_series(1, 3000) i;
}

teardown
{
  drop table son;
}

session s
step off { set enable_presorted_aggregate = off; }
step plain { select sum(p order by q), avg(p order by q desc) from son; }
step grouped { select g, sum(p order by q), max(p order by t), min(t order by p) from son group by g order by g; }
step sets { select g, sum(p order by q, t) from son group by grouping sets ((g), ()) order by g; }
step beside { select g, sum(p order by q), md5(string_agg(t, ',' order by id)) from son group by g order by g; }
step alone { select id, (select sum(o.p order by o.q) from son o where o.g = x.g and o.id < x.id) from son x where id between 10 and 14 order by id; }

permutation plain grouped sets beside alone off plain grouped sets beside alone
