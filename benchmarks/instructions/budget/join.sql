select a.branch, count(*), sum(e.amount) from entry e join account a on a.id = e.account group by a.branch order by a.branch;
select a.owner, e.amount, e.at from entry e join account a on a.id = e.account where a.branch = 7 order by e.amount desc, e.id limit 20;
select id from account a where not exists (select from entry e where e.account = a.id and e.amount < 0) order by id limit 20;
select * from (select id, account, sum(amount) over (partition by account order by at) from entry where account < 200) t order by 3 desc, 1 limit 10;
