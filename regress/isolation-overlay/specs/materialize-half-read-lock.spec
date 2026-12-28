# A join whose inner side is a Materialize still being filled from a table of several pages, while the rows it hands on are
# locked, or written after a wait: each row is locked, and fetched again, at its own place in the table.

setup
{
  create table few (k int, g int, v text);
  insert into few values (1, 300, ''), (2, 5, ''), (3, 310, ''), (4, 320, ''), (5, 7, ''), (6, 330, '');
  insert into few select 1000 + i, null, '' from generate_series(1, 4000) i;
  create table many (id int primary key, v text);
  insert into many select i, 'v' || i from generate_series(1, 1000) i;
  create table parts (id int primary key, v text) partition by range (id);
  create table parts1 partition of parts for values from (0) to (500);
  create table parts2 partition of parts for values from (500) to (2000);
  insert into parts select i, 'v' || i from generate_series(1, 1000) i;
}
setup { analyze few, many, parts; }

teardown
{
  drop table few, many, parts;
}

session s1
step b1 { begin; update many set v = 'n' where id = 296; }
step few1 { begin; update few set v = 'n' where k in (3, 4); }
step c1 { commit; }

session s2
setup
{
  set enable_hashjoin = off;
  set enable_mergejoin = off;
  set enable_indexscan = off;
  set enable_bitmapscan = off;
  set enable_indexonlyscan = off;
}
step begin { begin; }
step wait { select f.k, m.id, m.v from few f join many m on m.id between f.g - 5 and f.g for update of m; }
step lock { select f.k, m.id, m.v from few f join many m on m.id = f.g for update of m; }
step lockparts { select f.k, p.id, p.v from few f join parts p on p.id = f.g for update of p; }
step other { select f.k, m.id, m.v from few f join many m on m.id = f.g for update of f; }
step write { update few f set v = m.v from many m where m.id = f.g; }
step rows { select * from few where k < 7 order by k; }
step end { commit; }

session s3
step held { select id from many where id < 400 except select id from (select id from many where id < 400 for update skip locked) m order by id; }
step heldparts { select id from parts where id < 400 except select id from (select id from parts where id < 400 for update skip locked) p order by id; }

permutation b1 wait c1
permutation begin lock held end
permutation begin lockparts heldparts end
permutation few1 other c1
permutation few1 write c1 rows
