# A sorted set operation whose right side is a DISTINCT over a call that acts: its Sort reads the whole input before the first row, so
# every row is called for, and none when the left side is empty.

setup		{ CREATE TABLE sd_a (id int, n numeric(10,2)); INSERT INTO sd_a SELECT i, i * 1.5 FROM generate_series(1, 12) i; CREATE SEQUENCE sd_s; }
setup		{ CREATE FUNCTION sd_f(i int) RETURNS int LANGUAGE sql VOLATILE AS 'SELECT i * 0 + (nextval(''sd_s'') > 0)::int'; }
setup		{ ANALYZE sd_a; }

teardown	{ DROP TABLE sd_a; DROP FUNCTION sd_f; DROP SEQUENCE sd_s; }

session s1
setup		{ SET enable_hashagg = off; }
step inter	{ SELECT DISTINCT id, n, 1 FROM sd_a WHERE id < 9 INTERSECT SELECT DISTINCT id, n, sd_f(id) FROM sd_a WHERE id > 5 ORDER BY 1; }
step exall	{ SELECT DISTINCT id, n, 1 FROM sd_a WHERE id < 9 EXCEPT ALL (SELECT id, n, sd_f(id) FROM sd_a WHERE id > 5 UNION SELECT id, n, 1 FROM sd_a WHERE id = 1) ORDER BY 1; }
step calls	{ SELECT last_value FROM sd_s; }
step noleft	{ SELECT DISTINCT id, n, 1 FROM sd_a WHERE id < 0 INTERSECT SELECT DISTINCT id, n, sd_f(id) FROM sd_a ORDER BY 1; }

permutation inter calls exall calls noleft calls
