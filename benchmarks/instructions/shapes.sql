-- The shapes of SQL the 22 queries of TPC-H leave out or touch once, over the same tables: families of five queries each,
-- so that every kind of work weighs the same. run.py reads this file:
--   "--- Name"     starts a family; statements before its first query are its set-up, run once and not counted
--   "-- name"      starts a query
--   "-- before"    what follows runs ahead of each run of the query and is not counted; "-- run" ends it
-- Every query has one right answer: ties are broken, sums are numeric or rounded.

--- Scans
-- a range and a list
select count(*), sum(l_extendedprice) from lineitem where l_quantity between 10 and 20 and l_shipmode in ('AIR', 'MAIL', 'SHIP');
-- a pattern in the middle
select count(*), min(o_orderkey) from orders where o_comment like '%special%requests%';
-- many alternatives
select count(*) from lineitem where (l_quantity < 5 and l_discount > 0.08) or (l_tax = 0.03 and l_returnflag = 'R') or l_shipinstruct = 'NONE' or l_shipdate = l_commitdate;
-- arithmetic on every row
select sum(l_extendedprice * (1 - l_discount) * (1 + l_tax) - l_quantity * 2), max(l_extendedprice / l_quantity), sum(l_orderkey % 7 + l_partkey % 11) from lineitem;
-- whole rows of a slice
select * from orders where o_orderdate = date '1995-03-15';

--- Grouping
-- few groups, many aggregates
select l_shipmode, count(*), sum(l_quantity), min(l_shipdate), max(l_receiptdate), avg(l_tax), sum(l_extendedprice) from lineitem group by l_shipmode;
-- a group for every order
select count(*), sum(n), max(q) from (select l_orderkey, count(*) n, sum(l_quantity) q from lineitem group by l_orderkey) x;
-- text keys
select o_clerk, o_orderpriority, count(*), max(o_totalprice) from orders group by o_clerk, o_orderpriority having count(*) > 330;
-- distinct values in each group
select l_suppkey % 100 as s, count(distinct l_partkey), count(distinct l_shipdate) from lineitem group by 1;
-- a pivot with FILTER
select o_orderpriority, count(*) filter (where o_orderstatus = 'F') f, count(*) filter (where o_orderstatus = 'O') o, sum(o_totalprice) filter (where o_orderdate < date '1995-01-01') old, bool_or(o_shippriority > 0) from orders group by o_orderpriority;

--- Joins
-- a large table with a large one
select count(*), sum(o_totalprice - l_extendedprice) from lineitem join orders on o_orderkey = l_orderkey where l_linenumber <= 3;
-- LEFT JOIN, unmatched rows kept
select count(*), count(o_orderkey), sum(c_acctbal) from customer left join orders on o_custkey = c_custkey and o_totalprice > 200000;
-- FULL JOIN
select count(*), count(a.o_custkey), count(b.o_custkey) from (select o_custkey, max(o_orderdate) d from orders where o_orderdate < date '1994-01-01' group by 1) a full join (select o_custkey, min(o_orderdate) d from orders where o_orderdate > date '1997-01-01' group by 1) b on a.o_custkey = b.o_custkey;
-- what exists, less what does not
select count(*), sum(c_acctbal) from customer where exists (select from orders where o_custkey = c_custkey and o_orderstatus = 'P') and not exists (select from orders where o_custkey = c_custkey and o_orderpriority = '1-URGENT');
-- a range as the condition
select count(*), sum(b.s_acctbal) from supplier a join supplier b on b.s_acctbal between a.s_acctbal and a.s_acctbal + 20 and b.s_suppkey <> a.s_suppkey;

--- Sorting
-- the top of two keys
select o_orderkey, o_totalprice, o_orderdate from orders order by o_orderdate desc, o_totalprice desc, o_orderkey limit 50;
-- every row by a number
select l_extendedprice, l_orderkey, l_linenumber from lineitem order by l_extendedprice, l_orderkey, l_linenumber offset 6001100;
-- every row by a text
select o_comment, o_orderkey from orders order by o_comment, o_orderkey offset 1499950;
-- DISTINCT ON
select count(*), sum(o_totalprice) from (select distinct on (o_custkey) o_custkey, o_totalprice from orders order by o_custkey, o_orderdate desc, o_orderkey) x;
-- three keys in mixed directions
select ps_partkey, ps_suppkey, ps_availqty from partsupp order by ps_availqty desc, ps_supplycost, ps_partkey, ps_suppkey offset 799950;

--- Window functions
-- a rank in each partition
select count(*), sum(o_totalprice) from (select o_totalprice, rank() over (partition by o_custkey order by o_totalprice desc) r from orders) x where r = 1;
-- a running sum
select max(s), sum(s) from (select sum(o_totalprice) over (partition by o_clerk order by o_orderdate, o_orderkey) s from orders) x;
-- the row before and after
select count(*), sum(next - o_orderdate), min(o_orderdate - prev) from (select o_orderdate, lag(o_orderdate) over w prev, lead(o_orderdate) over w next from orders window w as (partition by o_custkey order by o_orderdate, o_orderkey)) x;
-- a moving average
select round(max(a), 4), round(sum(a), 4) from (select avg(o_totalprice) over (partition by o_custkey order by o_orderkey rows between 3 preceding and 3 following) a from orders) x;
-- a share of the whole
select o_orderpriority, bucket, count(*), round(max(share), 8) from (select o_orderpriority, ntile(4) over (partition by o_orderpriority order by o_totalprice, o_orderkey) bucket, o_totalprice / sum(o_totalprice) over (partition by o_orderpriority) share from orders where o_orderdate >= date '1997-01-01') x group by 1, 2;

--- Set operations
-- UNION
select count(*), sum(k) from (select o_custkey k from orders union select l_partkey from lineitem where l_quantity > 25 union select s_suppkey from supplier) x;
-- UNION ALL under an aggregate
select kind, count(*), sum(amount) from (select 'order' kind, o_totalprice amount, o_orderdate d from orders union all select 'line', l_extendedprice, l_shipdate from lineitem union all select 'part', p_retailprice, null from part) x where d is null or d < date '1996-01-01' group by kind;
-- INTERSECT
select count(*), sum(k) from (select o_custkey k from orders where o_orderdate < date '1993-06-01' intersect select o_custkey from orders where o_orderdate > date '1998-01-01') x;
-- EXCEPT
select count(*), sum(k) from (select c_custkey k from customer except select o_custkey from orders where o_totalprice > 100000) x;
-- EXCEPT ALL and INTERSECT ALL
select count(*), sum(k) from ((select o_custkey k from orders except all select o_custkey from orders where o_orderstatus = 'F') intersect all select o_custkey from orders where o_orderpriority < '3') x;

--- WITH
-- read twice
with t as (select o_custkey, sum(o_totalprice) s, count(*) n from orders group by o_custkey) select count(*), sum(a.s) from t a where a.s > (select avg(s) * 1.5 from t);
-- MATERIALIZED, joined with itself
with t as materialized (select o_custkey, date_trunc('year', o_orderdate) y, sum(o_totalprice) s from orders group by 1, 2) select a.y, count(*), sum(b.s - a.s) from t a join t b on a.o_custkey = b.o_custkey and b.y = a.y + interval '1 year' group by a.y;
-- three steps in a row
with a as (select l_orderkey, sum(l_extendedprice * (1 - l_discount)) v from lineitem group by 1), b as (select o_custkey, sum(v) v from a join orders on o_orderkey = l_orderkey group by 1), c as (select c_nationkey, sum(v) v, count(*) n from b join customer on c_custkey = o_custkey group by 1) select * from c;
-- RECURSIVE, a counter
with recursive t(n, a) as (select 1, 1::numeric union all select n + 1, (a * 31 + n) % 1000003 from t where n < 300000) select count(*), sum(a), max(a) from t;
-- RECURSIVE, a tree
with recursive t(id, depth) as (select p_partkey, 0 from part where p_partkey <= 3 union all select p.p_partkey, depth + 1 from t join part p on p.p_partkey between t.id * 4 and t.id * 4 + 3 where t.id * 4 <= 200000) select depth, count(*), sum(id) from t group by depth;

--- Subqueries
-- a scalar for each row
select count(*), sum(m) from (select (select max(o_totalprice) from orders where o_custkey = c_custkey) m from customer where c_custkey <= 60000) x;
-- LATERAL, the last three
select count(*), sum(o_totalprice) from customer cross join lateral (select o_totalprice from orders where o_custkey = c_custkey order by o_orderdate desc, o_orderkey limit 3) x where c_custkey <= 60000;
-- EXISTS with an inequality
select count(*) from orders a where o_orderdate >= date '1998-01-01' and exists (select from orders b where b.o_custkey = a.o_custkey and b.o_totalprice > a.o_totalprice * 2);
-- NOT IN and ALL
select count(*), sum(p_retailprice) from part where p_partkey not in (select l_partkey from lineitem where l_quantity = 50) and p_size >= all (select r_regionkey * 5 from region);
-- ARRAY of a subquery
select sum(cardinality(a)), max(a) from (select array(select o_orderkey from orders where o_custkey = c_custkey order by 1) a from customer where c_custkey <= 60000) x;

--- Grouping sets
-- ROLLUP
select l_returnflag, l_shipmode, extract(year from l_shipdate) y, count(*), sum(l_quantity) from lineitem group by rollup (1, 2, 3);
-- CUBE
select o_orderstatus, o_orderpriority, extract(year from o_orderdate) y, count(*), sum(o_totalprice) from orders group by cube (1, 2, 3);
-- GROUPING SETS with DISTINCT
select l_shipmode, l_linestatus, count(distinct l_suppkey), sum(l_tax) from lineitem where l_shipdate < date '1994-01-01' group by grouping sets ((l_shipmode), (l_linestatus), ());
-- a ROLLUP over a join
select n_name, c_mktsegment, grouping(n_name, c_mktsegment) g, count(*), sum(o_totalprice) from orders join customer on c_custkey = o_custkey join nation on n_nationkey = c_nationkey group by rollup (n_name, c_mktsegment);
-- many groups in two sets
select count(*), sum(n), max(s) from (select o_custkey, o_clerk, count(*) n, sum(o_totalprice) s from orders group by grouping sets ((o_custkey), (o_clerk), (o_custkey, o_orderstatus))) x;

--- Statistics
-- a median in each group
select o_orderpriority, percentile_cont(0.5) within group (order by o_totalprice) from orders group by 1;
-- medians of many small groups
select count(*), sum(m) from (select o_custkey, percentile_disc(0.5) within group (order by o_totalprice) m from orders group by 1) x;
-- several percentiles at once
select l_shipmode, percentile_disc(array[0.05, 0.25, 0.75, 0.95]) within group (order by l_extendedprice) from lineitem where l_shipdate >= date '1997-01-01' group by 1;
-- the most frequent value
select c_nationkey, mode() within group (order by c_mktsegment), mode() within group (order by substr(c_phone, 1, 4)) from customer group by 1;
-- deviation and correlation
select l_shipmode, round(stddev(l_extendedprice), 4), round(var_pop(l_quantity), 4), round(corr(l_quantity, l_extendedprice)::numeric, 6), round(regr_slope(l_extendedprice, l_quantity)::numeric, 4) from lineitem group by 1;

--- JSON
create table docs as select o_orderkey id, jsonb_build_object('customer', o_custkey, 'status', o_orderstatus, 'total', o_totalprice, 'clerk', jsonb_build_object('name', trim(o_clerk), 'priority', trim(o_orderpriority)), 'words', to_jsonb(string_to_array(o_comment, ' '))) doc from orders where o_orderkey <= 1200000;
alter table docs add primary key (id);
create index on docs using gin (doc jsonb_path_ops);
vacuum analyze docs;
-- fields of a document
select doc ->> 'status' s, doc #>> '{clerk,priority}' p, count(*), sum((doc ->> 'total')::numeric) from docs group by 1, 2;
-- containment by an index
select count(*), sum(n), sum(first) from generate_series(1, 60) k cross join lateral (select count(*) n, min(id) first from docs where doc @> jsonb_build_object('clerk', jsonb_build_object('name', 'Clerk#' || lpad(k::text, 9, '0'))) or doc @> jsonb_build_object('customer', k * 7, 'status', 'P')) x;
-- documents built and gathered
select count(*), sum(length(j::text)) from (select jsonb_agg(jsonb_build_object('k', o_orderkey, 'p', o_totalprice, 'd', o_orderdate) order by o_orderkey) j from orders where o_orderkey <= 1200000 group by o_custkey) x;
-- elements taken apart
select w, count(*) from docs cross join lateral jsonb_array_elements_text(doc -> 'words') w group by w having count(*) > 20000;
-- JSON_TABLE
select t.status, count(*), sum(t.total), count(distinct t.name) from docs cross join json_table(doc, '$' columns (status text path '$.status', total numeric path '$.total', name text path '$.clerk.name')) t where id <= 400000 group by 1;

--- Text
create extension if not exists pg_trgm;
create table notes as select o_orderkey id, o_comment body, to_tsvector('english', o_comment) words from orders where o_orderkey <= 1200000;
create index on notes using gin (words);
create index on notes using gin (body gin_trgm_ops);
vacuum analyze notes;
-- a key by a regular expression
select regexp_replace(o_clerk, '^Clerk#0*([0-9]).*$', '\1') k, count(*), min(o_comment) from orders group by 1;
-- words split and counted
select w, count(*) from orders cross join lateral string_to_table(o_comment, ' ') w where o_orderkey <= 1200000 group by w having count(*) > 20000;
-- functions of a string
select count(*), sum(length(replace(upper(o_comment), 'E', ''))), max(reverse(left(o_comment, 12))), count(*) filter (where strpos(o_comment, 'ironic') > 0), min(md5(o_comment)) from orders;
-- full-text search
select w, x.* from unnest(array['express', 'ironic', 'final', 'bold', 'silent']) w cross join lateral (select id, ts_rank(words, q)::numeric(10, 6) r from notes, to_tsquery('english', w || ' & (packages | deposits) & !regular') q where words @@ q order by r desc, id limit 20) x;
-- a pattern by trigrams
select count(*), min(id) from notes where body ilike '%unusual pinto%' or body ~ 'quick(ly)? final theod';

--- Arrays and series
create table baskets as select l_orderkey id, array_agg(l_partkey order by l_linenumber) parts from lineitem where l_orderkey <= 1200000 group by 1;
alter table baskets add primary key (id);
create index on baskets using gin (parts);
vacuum analyze baskets;
-- UNNEST and count
select count(*), sum(n) from (select p, count(*) n from baskets cross join unnest(parts) p group by p) x;
-- arrays gathered
select count(*), sum(cardinality(a)), max(a[1]) from (select l_partkey, array_agg(l_orderkey order by l_orderkey, l_linenumber) a from lineitem where l_orderkey <= 3000000 group by 1) x;
-- overlap by an index
select count(*), sum(cardinality(parts)) from baskets where parts && array(select p_partkey from part where p_partkey % 200 = 7);
-- a member of a long list
select count(*), sum(l_quantity) from lineitem where l_partkey = any (array(select p_partkey from part where p_size = 10));
-- a series
select count(*), sum(n % 97), max(n) from generate_series(1, 3000000) n where n % 3 <> 0;

--- Dates
-- by month
select date_trunc('month', o_orderdate) m, count(*), sum(o_totalprice) from orders group by 1;
-- a calendar with its gaps
select count(*), count(n), sum(n) from (select d, n from generate_series(date '1992-01-01', date '1998-12-31', interval '1 day') d left join (select o_orderdate, count(*) n from orders where o_orderpriority = '1-URGENT' and o_orderstatus = 'P' group by 1) x on x.o_orderdate = d) y;
-- parts of a date
select extract(isodow from l_shipdate) dow, extract(quarter from l_shipdate) q, count(*), sum(l_receiptdate - l_shipdate) from lineitem group by 1, 2;
-- formatted
select to_char(o_orderdate, 'YYYY-"W"IW') w, count(*), max(o_totalprice) from orders group by 1;
-- intervals and ranges
select count(*), max(age(l_receiptdate, l_shipdate)), count(*) filter (where daterange(l_shipdate, l_receiptdate, '[]') && daterange(l_commitdate, l_commitdate + 7)) from lineitem where l_shipdate + interval '1 month' > timestamp '1998-01-01';

--- Partitioned tables
create table orders_p (like orders) partition by range (o_orderdate);
select format('create table orders_p%s partition of orders_p for values from (%L) to (%L)', y, make_date(y, 1, 1), make_date(y + 1, 1, 1)) from generate_series(1992, 1998) y \gexec
insert into orders_p select * from orders;
alter table orders_p add primary key (o_orderkey, o_orderdate);
create index on orders_p (o_orderdate, o_orderkey);
vacuum analyze orders_p;
-- one partition is enough
select count(*), sum(o_totalprice) from orders_p where o_orderdate between date '1995-02-01' and date '1995-10-31';
-- a group over all of them
select extract(year from o_orderdate) y, o_orderpriority, count(*), sum(o_totalprice) from orders_p group by 1, 2;
-- in the order of an index
select count(*), sum(o_totalprice) from (select o_totalprice from orders_p order by o_orderdate, o_orderkey limit 200000) x;
-- a join
select count(*), sum(l_quantity) from orders_p join lineitem on l_orderkey = o_orderkey where o_orderdate >= date '1997-07-01' and l_returnflag = 'N';
-- a key without the partition's
select count(*), sum(o_totalprice) from generate_series(1, 1200000, 40) k join orders_p on o_orderkey = k;

--- Indexes
create table shipped as select l_orderkey, l_linenumber, l_shipdate, l_suppkey, l_quantity from lineitem order by l_shipdate, l_orderkey, l_linenumber;
create index on shipped using brin (l_shipdate);
create index on shipped (l_suppkey);
create index on shipped (l_quantity, l_suppkey);
create table spots as select row_number() over () id, point(l_orderkey % 1000, l_partkey % 1000) p from lineitem where l_linenumber = 1 and l_orderkey <= 1200000;
create index on spots using gist (p);
vacuum analyze shipped;
vacuum analyze spots;
-- the index alone
select count(*), max(l_suppkey) from shipped where l_quantity between 3 and 6;
-- many single rows
select count(*), sum(o_totalprice) from generate_series(1, 6000000, 60) k join orders on o_orderkey = k;
-- two bitmaps
select count(*), sum(n), sum(s) from generate_series(1, 20) k cross join lateral (select count(*) n, sum(l_linenumber) s from shipped where l_suppkey in (k, k * 7, k * 77, k * 477) or (l_quantity = k and l_suppkey < 300)) x;
-- BRIN
select m, x.* from generate_series(1, 12) m cross join lateral (select count(*) n, sum(l_quantity) q from shipped where l_shipdate between make_date(1994, m, 1) and make_date(1994, m, 28)) x;
-- GiST, in a box and nearest
select k, (select count(*) from spots where p <@ box(point(k * 40, k * 30), point(k * 40 + 150, k * 30 + 150))) inside, (select sum(d) from (select round((p <-> point(k * 40 + 0.3, 500.4))::numeric, 6) d from spots order by p <-> point(k * 40 + 0.3, 500.4) limit 2000) x) near from generate_series(1, 20) k;

--- Writing
-- INSERT .. SELECT with two indexes
-- before
drop table if exists w1; create table w1 (like orders); alter table w1 add primary key (o_orderkey); create index on w1 (o_custkey);
-- run
insert into w1 select * from orders where o_orderkey between 1 and 1200000;
-- UPDATE from a join
-- before
drop table if exists w2; create table w2 as select * from orders where o_orderkey <= 1200000; vacuum analyze w2;
-- run
update w2 set o_totalprice = o_totalprice + c_acctbal, o_comment = c_mktsegment from customer where c_custkey = o_custkey and c_acctbal > 0;
-- DELETE with USING
-- before
drop table if exists w3; create table w3 as select * from orders where o_orderkey <= 1200000; vacuum analyze w3;
-- run
delete from w3 using customer where c_custkey = o_custkey and c_mktsegment in ('BUILDING', 'MACHINERY');
-- ON CONFLICT DO UPDATE
-- before
drop table if exists w4; create table w4 as select o_custkey k, count(*) n, sum(o_totalprice) s from orders where o_orderdate < date '1994-01-01' group by 1; alter table w4 add primary key (k); vacuum analyze w4;
-- run
insert into w4 select o_custkey, count(*), sum(o_totalprice) from orders where o_orderdate >= date '1994-01-01' group by 1 on conflict (k) do update set n = w4.n + excluded.n, s = w4.s + excluded.s;
-- MERGE
-- before
drop table if exists w5; create table w5 as select ps_partkey, ps_suppkey, ps_availqty from partsupp where ps_partkey % 2 = 0; alter table w5 add primary key (ps_partkey, ps_suppkey); vacuum analyze w5;
-- run
merge into w5 t using (select ps_partkey, ps_suppkey, ps_availqty from partsupp where ps_partkey <= 100000) s on t.ps_partkey = s.ps_partkey and t.ps_suppkey = s.ps_suppkey when matched and s.ps_availqty < 1000 then delete when matched then update set ps_availqty = t.ps_availqty + s.ps_availqty when not matched then insert values (s.ps_partkey, s.ps_suppkey, s.ps_availqty);

--- Constraints and triggers
-- a foreign key checked
-- before
drop table if exists k1; create table k1 (id int, cust int not null references customer (c_custkey), total numeric);
-- run
insert into k1 select o_orderkey, o_custkey, o_totalprice from orders where o_orderkey <= 800000;
-- a cascade
-- before
drop table if exists k2, k2p; create table k2p as select o_orderkey id from orders where o_orderkey <= 200000; alter table k2p add primary key (id); create table k2 as select l_orderkey id, l_partkey p from lineitem where l_orderkey <= 200000; create index on k2 (id); alter table k2 add foreign key (id) references k2p on delete cascade; vacuum analyze k2p; vacuum analyze k2;
-- run
delete from k2p where id % 3 = 0;
-- a trigger for each row
-- before
drop table if exists k3; create table k3 (id bigint, total numeric, note text); create or replace function k3_note() returns trigger language plpgsql as $$begin new.note := 'order ' || new.id; if new.total > 200000 then new.total := new.total * 0.9; end if; return new; end$$; create trigger t before insert on k3 for each row execute function k3_note();
-- run
insert into k3 select o_orderkey, o_totalprice from orders where o_orderkey <= 800000;
-- checks and a generated column
-- before
drop table if exists k4; create table k4 (id bigint not null, price numeric check (price > 0), off numeric check (off between 0 and 1), net numeric generated always as (price * (1 - off)) stored);
-- run
insert into k4 (id, price, off) select l_orderkey, l_extendedprice, l_discount from lineitem where l_orderkey <= 1200000;
-- rows moved by a WITH query
-- before
drop table if exists k5, k5old; create table k5 as select * from orders where o_orderkey <= 1200000; create table k5old (like k5); vacuum analyze k5;
-- run
with gone as (delete from k5 where o_orderdate < date '1995-01-01' returning *), kept as (insert into k5old select * from gone returning o_totalprice) select count(*), sum(o_totalprice) from kept;

--- Functions
create function price_after(p numeric, d numeric) returns numeric language sql immutable as 'select p * (1 - d)';
create function grade(q numeric) returns text language plpgsql immutable as $$begin if q < 10 then return 'low'; elsif q < 40 then return 'middle'; end if; return 'high'; end$$;
create function collatz(top int) returns bigint language plpgsql as $$declare n bigint; steps bigint := 0; begin for i in 1..top loop n := i; while n <> 1 loop if n % 2 = 0 then n := n / 2; else n := 3 * n + 1; end if; steps := steps + 1; end loop; end loop; return steps; end$$;
create function spent(top int) returns numeric language plpgsql as $$declare s numeric := 0; t numeric; begin for i in 1..top loop select sum(o_totalprice) into t from orders where o_custkey = i; s := s + coalesce(t, 0); end loop; return s; end$$;
create function walk() returns numeric language plpgsql as $$declare c cursor for select o_orderkey, o_totalprice from orders where o_orderkey <= 800000; k bigint; t numeric; s numeric := 0; begin open c; loop fetch c into k, t; exit when not found; begin s := s + t / (k % 100); exception when division_by_zero then s := s + 1; end; end loop; close c; return round(s, 4); end$$;
-- SQL, for each row
select sum(price_after(l_extendedprice, l_discount)) from lineitem;
-- PL/pgSQL, for each row
select grade(l_quantity), count(*) from lineitem where l_orderkey <= 2000000 group by 1;
-- loops
select collatz(30000);
-- a query in a loop
select spent(60000);
-- a cursor and caught errors
select walk();

--- Column store
create access method pgrcolumnar type table handler heap_tableam_handler;
create table lineitem_c (like lineitem) using pgrcolumnar;
insert into lineitem_c select * from lineitem order by l_shipdate, l_orderkey, l_linenumber;
vacuum analyze lineitem_c;
-- two columns of sixteen
select sum(l_extendedprice * l_discount) from lineitem_c where l_discount between 0.03 and 0.05;
-- a slice by date
select l_shipmode, count(*), sum(l_extendedprice) from lineitem_c where l_shipdate between date '1996-02-01' and date '1996-03-31' group by 1;
-- text and distinct values
select l_shipinstruct, l_shipmode, count(*), count(distinct l_suppkey) from lineitem_c group by 1, 2;
-- a join with a row table
select o_orderpriority, count(*), sum(l_quantity) from lineitem_c join orders on o_orderkey = l_orderkey where l_shipdate > date '1997-06-01' group by 1;
-- the top rows
select * from lineitem_c order by l_extendedprice desc, l_orderkey, l_linenumber limit 20;

--- Little memory
-- a join that spills
set work_mem = '2MB'; set max_parallel_workers_per_gather = 0; select count(*), sum(l_quantity) from lineitem join orders on o_orderkey = l_orderkey where o_orderstatus <> 'P';
-- a sort that spills
set work_mem = '2MB'; set max_parallel_workers_per_gather = 0; select o_clerk, o_orderkey from orders order by o_clerk, o_orderkey offset 1499950;
-- groups that spill
set work_mem = '2MB'; set max_parallel_workers_per_gather = 0; select count(*), sum(n) from (select l_partkey, l_suppkey, count(*) n from lineitem group by 1, 2) x;
-- distinct values that spill
set work_mem = '2MB'; set max_parallel_workers_per_gather = 0; select count(distinct o_comment), count(distinct o_totalprice) from orders;
-- a window that spills
set work_mem = '2MB'; set max_parallel_workers_per_gather = 0; select count(*), sum(n) from (select count(*) over (partition by o_orderstatus) n from orders) x;

--- Definitions
-- an index on text
-- before
drop index if exists d1;
-- run
create index d1 on orders (o_clerk, o_comment);
-- a partial index on an expression
-- before
drop index if exists d2;
-- run
create index d2 on lineitem (lower(l_shipmode), (l_extendedprice * l_discount)) where l_returnflag <> 'N';
-- a table from a query
-- before
drop table if exists d3;
-- run
create table d3 as select l_partkey, l_suppkey, sum(l_quantity) q, max(l_shipdate) d from lineitem group by 1, 2;
-- a column of another type
-- before
drop table if exists d4; create table d4 as select o_orderkey, o_custkey, o_totalprice, o_comment from orders; alter table d4 add primary key (o_orderkey);
-- run
alter table d4 alter o_custkey type bigint, alter o_totalprice type text;
-- a materialized view refreshed
-- before
drop materialized view if exists d5; create materialized view d5 as select o_custkey, count(*) n, sum(o_totalprice) s from orders group by 1; create unique index on d5 (o_custkey);
-- run
refresh materialized view concurrently d5;
