# What a FROM function or a VALUES row computed is the row's for as long as it is joined, however often the reader stops
# inside it; and a statement whose only other plan runs a volatile call more often than its first one runs
# row by row, so that it calls it as often as PostgreSQL does (120 and 3).

setup
{
  create sequence held_s;
  create table many (id int, s text);
  insert into many select i, 'M' || i from generate_series(1, 3000) i;
  create table two (n int);
  insert into two select generate_series(1, 40);
  create table doc (id int, owner text);
  insert into doc select i, case when i % 3 = 0 then 'hidden' else 'own' end from generate_series(1, 3000) i;
  create view shown with (security_barrier) as select d.id, d.owner from lower('HIDDEN' || pg_backend_pid() * 0) h join doc d on d.owner || '0' is distinct from h;
  create table log (n int);
  create function writes() returns setof int language plpgsql volatile as 'begin for i in 1..3 loop insert into log values (i); return next i; end loop; end';
}
setup { analyze; }

teardown
{
  drop view shown;
  drop function writes();
  drop table many, two, doc, log;
  drop sequence held_s;
}

session s1
step function { create temp table r as select u, m.id from upper('abc' || pg_backend_pid() * 0) u, many m; select count(*), count(u), min(u), max(u) from r; drop table r; }
step long { create temp table r as select u, m.id from repeat('x' || pg_backend_pid() * 0, 5000) u, many m; select count(*), count(u), min(length(u)), max(length(u)) from r; drop table r; }
step number { create temp table r as select u, m.id from nextval('held_s') u, many m; select count(*), count(distinct u) from r; drop table r; }
step both { create temp table r as select f.*, m.id from rows from (upper('a' || pg_backend_pid() * 0), generate_series(1, 3)) with ordinality f (u, g, o), many m; select o, g, u, count(*) from r group by 1, 2, 3 order by 1; drop table r; }
step materialized { with w as materialized (select u, i from upper('abc' || pg_backend_pid() * 0) u, generate_series(1, 3000) i) select count(u), count(*) from w; }
step barrier { create temp table r as select * from shown; select owner, count(*) from r group by 1; drop table r; }
step cursor { begin; declare c cursor for select u, m.id from upper('m7' || pg_backend_pid() * 0) u join many m on m.s <> u where m.id < 9; fetch 3 from c; fetch 9 from c; commit; }
step values { create temp table r as select q.a, q.x, i from (values (1, nextval('held_s')), (2, nextval('held_s'))) q (a, x), generate_series(1, 3000) i where i <> q.x * 100000; select a, count(*), count(distinct x) from r group by 1 order by 1; drop table r; }
step uuids { create temp table r as select q.a, q.x, m.id from (values (1, gen_random_uuid()), (2, gen_random_uuid())) q (a, x), many m; select a, count(*), count(distinct x), count(x) from r group by 1 order by 1; drop table r; }
step replan { create temp table r as select x, n from two left join (select writes() x) y on x < two.n + 9 and x <> 7; select count(*) from r; select count(*) from log; drop table r; truncate log; }

permutation function long number both materialized barrier cursor values uuids replan
