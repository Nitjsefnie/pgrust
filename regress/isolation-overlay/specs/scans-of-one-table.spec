# Two scans of one table in a statement each read by their own conditions: a nest loop's inner beside a TID scan or a sample
# of its table, two inners over a column table that is read by rows (it holds a deleted one), the rows a top fetches at
# its end beside a TID scan, and both beside an index scan of many rows, which runs as a bitmap.

setup
{
  create table few (id int, g int);
  insert into few select i, i % 7 from generate_series(1, 40) i;
  create table many (id int, g int);
  insert into many select i, i % 5 from generate_series(1, 400) i;
  create table cols (id int, g int) using pgrcolumnar;
  insert into cols select i, i % 5 from generate_series(1, 400) i;
  create table doc (id int);
  insert into doc select generate_series(1, 12);
  create table wide (id int, g int, a text, b text, c text, s int);
  insert into wide select i, (i * 7919) % 60000, 'a' || i, repeat('b' || i, 8), repeat('c' || i, 8), case when i % 20 = 0 then i end from generate_series(1, 60000) i;
  create index on wide (s);
}
setup { vacuum analyze few; }
setup { vacuum analyze many; }
setup { vacuum analyze cols; }
setup { vacuum analyze wide; }
setup
{
  delete from cols where id = 390;
  alter table doc enable row level security;
  create policy p on doc using (id <> all (array(select b.id from few a join cols b on b.id between a.g and a.g + 1 union all select b.id from few a join cols b on b.id > a.g and b.id < 3)));
  create role scans_reader;
  grant select on doc, few, cols to scans_reader;
}

teardown
{
  drop table few, many, cols, doc, wide;
  drop role scans_reader;
}

session s1
step tid { select count(*), sum(id) from ((select a.g, b.id from (select max(g) g from few) a join many b on b.id between a.g and a.g + 1) union all (select id, count(*)::int from many where ctid = '(0,5)' group by id)) x; }
step sample { select count(*), sum(id) from ((select a.g, b.id from (select max(g) g from few) a join many b on b.id between a.g and a.g + 1) union all (select max(id), 1 from many tablesample system (100))) x; }
step subquery { select count(*), sum(n) from (select (select count(*) from many b where b.id between a.g and a.g + 1) n from (select max(g) g from few) a union all select max(id) from many tablesample system (100)) x; }
step rows { select count(*), sum(id) from (select b.id from few a join cols b on b.id between a.g and a.g + 1 union all select b.id from few a join cols b on b.id > a.g and b.id < 3) x; }
step policy { set role scans_reader; select id from doc order by id; reset role; }
step delete { begin; delete from cols where id in ((select b.id from (select distinct g from few) a join cols b on b.id between a.g and a.g + 1) union all (select id from cols where id between 151 and 152 group by id) union all (select id from cols where id > 399)); select count(*), sum(id) from cols; rollback; }
step top { select * from ((select a from wide order by g limit 1) union all (select a from wide where ctid = '(3,4)')) x order by a; }
step topnone { select count(*) from ((select a from wide order by g limit 1 offset 70000) union all (select a from wide tablesample system (100) where id < 3)) x; }
step toptwo { select * from ((select a from wide order by g limit 1) union all (select b from wide where ctid = '(3,4)') union all (select c from wide where id > 9 order by g desc limit 1)) x order by a; }
step bitmap { select count(*), sum(id) from (select b.id from (select max(g) g from few) a join wide b on b.g between a.g and a.g + 9 union all select max(id) from wide where s is not null) x; }
step bitmapsub { select count(*), sum(n) from (select (select count(*) from wide b where b.g between a.g and a.g + 9) n from (select max(g) g from few) a union all select max(id) from wide where s > 100) x; }
step bitmaptop { select * from ((select a from wide order by g limit 1) union all (select a from wide where s > 100 order by g limit 1)) x order by a; }

permutation tid sample subquery rows policy delete top topnone toptwo bitmap bitmapsub bitmaptop
