# EXCEPT and INTERSECT run again for every outer row. An empty left side leaves the right side unread; what the right side
# asks for only when it runs (an InitPlan, a CTE) is still there at the next outer row.

setup
{
 CREATE TABLE so_a (id int);
 INSERT INTO so_a SELECT i % 7 FROM generate_series(1, 25) i;
 CREATE TABLE so_b (id int);
 INSERT INTO so_b SELECT i % 9 FROM generate_series(1, 40) i;
 CREATE TABLE so_k (k int, v int);
 INSERT INTO so_k SELECT i % 10, i FROM generate_series(0, 29) i;
 CREATE TABLE so_o (n int, k int);
 INSERT INTO so_o VALUES (1, 0), (2, 3), (3, 4), (4, 0), (5, 5);
 CREATE FUNCTION so_show(r text) RETURNS TABLE (op text, n int, ids text) LANGUAGE plpgsql AS $$
  BEGIN
   FOREACH op IN ARRAY ARRAY['EXCEPT', 'EXCEPT ALL', 'INTERSECT', 'INTERSECT ALL'] LOOP
    FOR n, ids IN EXECUTE format('SELECT o.n, (SELECT string_agg(id::text, '','' ORDER BY id) FROM (SELECT id FROM so_a WHERE id < o.k %s %s) x) FROM so_o o ORDER BY 1', op, r)
    LOOP RETURN NEXT; END LOOP;
   END LOOP;
  END $$;
}
setup		{ ANALYZE so_a; ANALYZE so_b; ANALYZE so_k; ANALYZE so_o; }

teardown
{
 DROP TABLE so_a, so_b, so_k, so_o;
 DROP FUNCTION so_show(text);
}

session s1
step sorted	{ SET enable_hashagg = off; }
step initplan	{ SELECT * FROM so_show('SELECT id FROM so_b WHERE id <= o.k + 1 AND id < (SELECT count(*) FROM so_k)'); }
step unrelated	{ SELECT * FROM so_show('SELECT k FROM so_k WHERE v < (SELECT 5)'); }
step cte	{ SELECT * FROM so_show('(WITH c AS MATERIALIZED (SELECT k FROM so_k WHERE v < 8) SELECT k FROM c WHERE k <= o.k + 1)'); }
step nested	{ SELECT * FROM so_show('(SELECT id FROM so_b WHERE id <= o.k + 1 EXCEPT SELECT k FROM so_k WHERE v < (SELECT 2) AND k < o.k)'); }
teardown	{ RESET enable_hashagg; }

permutation initplan unrelated cte nested
permutation sorted initplan unrelated cte nested
