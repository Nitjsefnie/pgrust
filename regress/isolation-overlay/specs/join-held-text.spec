# A row's computed text stays right for all its matches: the end hands rows on in blocks (one row a block under a row
# lock, 64 otherwise) and takes the results' memory back after each block, though the row in front of a join, a
# set-returning function or a set operation has more rows to come.

setup
{
  create table few (id int, g int);
  insert into few values (1, 1), (2, 1), (3, 2);
  insert into few select i, 1000 + i from generate_series(10, 9000) i;
  create table many (id int primary key, g int) with (autovacuum_enabled = off);
  insert into many select i, 100000 + i from generate_series(1, 2000) i;
  analyze few;
  analyze many;
  insert into many select i, 1 from generate_series(3001, 3200) i;
}

teardown
{
  drop table if exists few, many, got;
}

session s1
setup { set enable_mergejoin = off; set enable_nestloop = off; }
step hash { create table got as select q.x, q.y, 'p' || b.id p from (select id, g, 'c' || id x, id * 1.5 y from few offset 0) q join many b on b.g = q.g; }
step left { create table got as select q.x, q.y, 'p' || b.id p from (select id, g, 'c' || id x, id * 1.5 y from few offset 0) q left join many b on b.g = q.g; }
step full { create table got as select q.x, q.y, 'p' || b.id p from (select id, g, 'c' || id x, id * 1.5 y from few offset 0) q full join many b on b.g = q.g; }
step held { select x, y, count(*), count(distinct p) from got group by x, y having count(*) > 1 order by x; drop table got; }
step lock { select m.id, q.x, 'p' || q.id p from many m join (select id, g, 'c' || id x from few offset 0) q on q.g = m.g where m.id < 3004 for update of m; }

permutation hash held
permutation left held
permutation full held
permutation lock
