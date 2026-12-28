# A hash right semi join as a nested loop's inner side whose rows the join above reads by the column of the hashed table's partner:
# reads and writes. (Refused by name, as every plan of theirs: FOR UPDATE; a row another transaction changed meanwhile ends the write.)

setup
{
 CREATE TABLE rsn_t (id int, x text);
 INSERT INTO rsn_t SELECT i, 'x' || i FROM generate_series(1, 3) i;
 CREATE TABLE rsn_b (id int PRIMARY KEY, g int);
 INSERT INTO rsn_b SELECT i, i % 5 FROM generate_series(1, 2000) i;
 CREATE TABLE rsn_m (id int, g int);
 INSERT INTO rsn_m SELECT i % 200, i FROM generate_series(1, 600) i;
 CREATE TABLE rsn_z (id int, g int);
 INSERT INTO rsn_z SELECT i % 2000, i % 5 FROM generate_series(1, 6000) i;
 CREATE INDEX ON rsn_z (id);
 CREATE TABLE rsn_l (id int);
}
setup		{ ANALYZE rsn_t, rsn_b, rsn_m, rsn_z; }
teardown	{ DROP TABLE rsn_t, rsn_b, rsn_m, rsn_z, rsn_l; }

session s1
step sel	{ SELECT a.id FROM rsn_t a JOIN rsn_b b ON a.id = b.id WHERE EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id)) ORDER BY 1; }
step b1		{ BEGIN; }
step ins	{ INSERT INTO rsn_l SELECT a.id FROM rsn_t a JOIN rsn_b b ON a.id = b.id WHERE EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id)); }
step beside	{ WITH l AS (INSERT INTO rsn_l VALUES (0)) SELECT a.id FROM rsn_t a JOIN rsn_b b ON a.id = b.id WHERE EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id)) ORDER BY 1; }
step del	{ DELETE FROM rsn_t a USING rsn_b b WHERE a.id = b.id AND EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id)); }
step upd	{ UPDATE rsn_t a SET x = 'new' FROM rsn_b b WHERE a.id = b.id AND EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id)); }
step other	{ UPDATE rsn_b b SET g = -1 FROM rsn_t a WHERE a.id = b.id AND EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id)); }
step mrg	{ MERGE INTO rsn_l l USING (SELECT a.id FROM rsn_t a JOIN rsn_b b ON a.id = b.id WHERE EXISTS (SELECT FROM rsn_m m WHERE m.id = a.id AND EXISTS (SELECT FROM rsn_z z WHERE z.id = m.id))) s ON l.id = s.id WHEN NOT MATCHED THEN INSERT VALUES (s.id); }
step rows	{ SELECT id, x FROM rsn_t ORDER BY id; }
step log	{ SELECT id FROM rsn_l ORDER BY id; SELECT count(*) FROM rsn_b WHERE g = -1; }
step r1		{ ROLLBACK; }

permutation sel b1 ins log r1
permutation b1 beside log r1
permutation b1 del rows r1
permutation b1 upd rows r1
permutation b1 other log r1
permutation b1 mrg log r1
