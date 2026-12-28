do $$ declare b numeric; begin for i in 1..1500 loop select balance into b from account where id = i * 13; update account set balance = b - 1 where id = i * 13; insert into entry values (1000000 + i, i * 13, -1, '2025-01-01', null); end loop; end $$;
select sum(balance) from account;
