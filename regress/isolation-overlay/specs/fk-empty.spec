# A foreign key added to a table without a block is valid at once: no query looks for rows of it. One with rows, of a heap
# or a column store, and one whose rows are all deleted, is looked through as before.
# A query would open the table's index and keep its lock until the transaction ends: PostgreSQL's does.

setup
{
 CREATE TABLE fke_p (id int PRIMARY KEY);
 INSERT INTO fke_p VALUES (1);
 CREATE TABLE fke_e (r int);
 CREATE INDEX fke_e_i ON fke_e (r);
 CREATE TABLE fke_h (r int);
 INSERT INTO fke_h VALUES (2);
 CREATE TABLE fke_c (r int) USING pgrcolumnar;
 INSERT INTO fke_c VALUES (2);
 CREATE TABLE fke_t (r int) PARTITION BY LIST (r);
 CREATE TABLE fke_t1 PARTITION OF fke_t FOR VALUES IN (1);
 CREATE TABLE fke_t2 PARTITION OF fke_t FOR VALUES IN (2);
 INSERT INTO fke_t VALUES (2);
}

teardown { DROP TABLE fke_e, fke_h, fke_c, fke_t, fke_p; }

session s
step empty
{
 BEGIN;
 ALTER TABLE fke_e ADD CONSTRAINT fke_e_r FOREIGN KEY (r) REFERENCES fke_p;
 SELECT count(*) AS index_opened FROM pg_locks WHERE relation = 'fke_e_i'::regclass;
 COMMIT;
 SELECT convalidated FROM pg_constraint WHERE conname = 'fke_e_r';
}
step checks { INSERT INTO fke_e VALUES (2); }
step heap { ALTER TABLE fke_h ADD CONSTRAINT fke_h_r FOREIGN KEY (r) REFERENCES fke_p; }
step deleted { DELETE FROM fke_h; ALTER TABLE fke_h ADD CONSTRAINT fke_h_r FOREIGN KEY (r) REFERENCES fke_p; }
step columns { ALTER TABLE fke_c ADD CONSTRAINT fke_c_r FOREIGN KEY (r) REFERENCES fke_p; }
step parts { ALTER TABLE fke_t ADD CONSTRAINT fke_t_r FOREIGN KEY (r) REFERENCES fke_p; }
step same
{
 BEGIN;
 CREATE TEMP TABLE fke_n (r int);
 INSERT INTO fke_n VALUES (2);
 CREATE TEMP TABLE fke_q (id int PRIMARY KEY);
 ALTER TABLE fke_n ADD FOREIGN KEY (r) REFERENCES fke_q;
}
step end { ROLLBACK; }

permutation empty checks heap deleted columns parts same end
