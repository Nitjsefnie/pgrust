create table archive (like entry including all);
insert into archive select * from entry where id <= 20000;
update archive set amount = amount * 1.1 where id % 2 = 0;
delete from archive where id % 5 = 0;
create index on archive (at);
