create table account (id int primary key, owner text not null, branch int not null, balance numeric(15,2) not null, opened date not null);
insert into account select g, 'owner ' || g % 5000, g % 40, (g * 7919 % 1000003) / 100.0, date '2020-01-01' + g % 2000 from generate_series(1, 20000) g;
create table entry (id bigint primary key, account int not null references account, amount numeric(15,2) not null, at timestamp not null, note text);
insert into entry select g, 1 + (g * 7919) % 20000, (g::bigint * 104729 % 200003 - 100000) / 100.0, timestamp '2024-01-01' + g * interval '7 minutes', case when g % 5 = 0 then 'note ' || g % 997 end from generate_series(1, 60000) g;
create index on entry (account);
create access method pgrcolumnar type table handler heap_tableam_handler;
create table entry_columns using pgrcolumnar as select * from entry;
-- 300 rows a point: the sample is every row of the largest table, so each run gets the same statistics and plans
set default_statistics_target = 200;
vacuum analyze;
