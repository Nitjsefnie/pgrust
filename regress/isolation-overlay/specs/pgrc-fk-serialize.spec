# A foreign key's action (CASCADE, SET NULL) of a REPEATABLE READ transaction finds a child row committed after its snapshot: a serialization
# failure, as on a heap table. On a column table the child the transaction cannot see was deleted or changed. The transaction's own later
# child row is no such row.

setup
{
 CREATE TABLE fs_p (id int PRIMARY KEY, y int);
 INSERT INTO fs_p SELECT i, 0 FROM generate_series(1, 6) i;
 CREATE TABLE fs_ca (id int, p int REFERENCES fs_p ON DELETE CASCADE ON UPDATE CASCADE, x int) USING pgrcolumnar;
 CREATE TABLE fs_sn (id int, p int REFERENCES fs_p ON DELETE SET NULL ON UPDATE SET NULL, x int) USING pgrcolumnar;
 INSERT INTO fs_ca VALUES (2, 2, 0); INSERT INTO fs_sn VALUES (3, 3, 0);
}
teardown { DROP TABLE fs_ca, fs_sn, fs_p; }
session s1
step b1 { BEGIN; }
step r1 { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM fs_p; }
step d2 { DELETE FROM fs_p WHERE id = 2; }
step d3 { DELETE FROM fs_p WHERE id = 3; }
step u2 { UPDATE fs_p SET id = 12 WHERE id = 2; }
step u3 { UPDATE fs_p SET id = 13 WHERE id = 3; }
step o2 { INSERT INTO fs_ca VALUES (23, 2, 0); }
step o3 { INSERT INTO fs_sn VALUES (34, 3, 0); }
step c1 { COMMIT; }
session s2
step b2 { BEGIN; }
step i2 { INSERT INTO fs_ca VALUES (22, 2, 0); }
step i3 { INSERT INTO fs_sn VALUES (33, 3, 0); }
step m2 { UPDATE fs_ca SET x = x + 1 WHERE id = 2; }
step m3 { UPDATE fs_sn SET x = x + 1 WHERE id = 3; }
step c2 { COMMIT; }
session s3
step see { SELECT 'ca' t, * FROM fs_ca UNION ALL SELECT 'sn', * FROM fs_sn UNION ALL SELECT 'p', id, NULL, NULL FROM fs_p ORDER BY 1, 2; }
permutation r1 b2 i2 c2 d2 c1 see
permutation r1 b2 i3 c2 d3 c1 see
permutation r1 b2 i2 c2 u2 c1 see
permutation r1 b2 m2 c2 d2 c1 see
permutation r1 b2 m3 c2 u3 c1 see
permutation r1 o2 o3 d2 u3 c1 see
permutation b1 b2 m2 d2 c2 c1 see
