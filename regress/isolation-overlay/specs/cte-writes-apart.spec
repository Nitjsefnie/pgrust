# A data-modifying WITH query whose rows another write of the statement takes: read many rows at a time where nothing
# sees the order of the two writes, row by row where a trigger, a check, a function of an index or a generated column, a
# sequence or the table itself shows it.

setup
{
 CREATE TABLE cwa_a (id int PRIMARY KEY, t text NOT NULL);
 CREATE TABLE cwa_b (id int PRIMARY KEY, t text NOT NULL);
 CREATE TABLE cwa_s (id int, t text);
 INSERT INTO cwa_s SELECT g, 'row ' || g FROM generate_series(1, 9000) g;
 CREATE FUNCTION cwa_say(w text, i int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE '% %', w, i; RETURN i; END $$;
 CREATE FUNCTION cwa_trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE '% %', tg_name, new.id; RETURN new; END $$;
 CREATE TABLE cwa_c1 (id int CHECK (cwa_say('check 1', id) > 0));
 CREATE TABLE cwa_c2 (id int CHECK (cwa_say('check 2', id) > 0));
 CREATE TABLE cwa_i1 (id int);
 CREATE TABLE cwa_i2 (id int);
 CREATE INDEX ON cwa_i1 (cwa_say('index 1', id));
 CREATE INDEX ON cwa_i2 (id) WHERE cwa_say('index 2', id) > 0;
 CREATE TABLE cwa_g1 (id int, g int GENERATED ALWAYS AS (cwa_say('generated 1', id)) STORED);
 CREATE TABLE cwa_g2 (id int, g int GENERATED ALWAYS AS (cwa_say('generated 2', id)) STORED);
 CREATE TABLE cwa_t1 (id int);
 CREATE TABLE cwa_t2 (id int);
 CREATE TRIGGER "trigger 1" BEFORE INSERT ON cwa_t1 FOR EACH ROW EXECUTE FUNCTION cwa_trg();
 CREATE TRIGGER "trigger 2" BEFORE INSERT ON cwa_t2 FOR EACH ROW EXECUTE FUNCTION cwa_trg();
 CREATE TABLE cwa_n1 (id int, n int);
 CREATE TABLE cwa_n2 (id int, n int);
 CREATE SEQUENCE cwa_q;
}

teardown
{
 DROP TABLE cwa_a, cwa_b, cwa_s, cwa_c1, cwa_c2, cwa_i1, cwa_i2, cwa_g1, cwa_g2, cwa_t1, cwa_t2, cwa_n1, cwa_n2;
 DROP SEQUENCE cwa_q;
 DROP FUNCTION cwa_say(text, int), cwa_trg();
}

session s1
step fill { INSERT INTO cwa_a SELECT * FROM cwa_s; }
step move { WITH gone AS (DELETE FROM cwa_a WHERE id % 3 < 2 RETURNING *), kept AS (INSERT INTO cwa_b SELECT * FROM gone RETURNING id) SELECT count(*), sum(id) FROM kept; }
step back { WITH gone AS (DELETE FROM cwa_b WHERE id > 100 RETURNING *), part AS (INSERT INTO cwa_a SELECT * FROM gone WHERE id % 2 = 0 RETURNING id) SELECT (SELECT count(*) FROM gone), id FROM part ORDER BY id LIMIT 3; }
step few { WITH gone AS (DELETE FROM cwa_b RETURNING *), part AS (INSERT INTO cwa_s SELECT * FROM gone LIMIT 2 RETURNING id) SELECT count(*) FROM part; }
step look { SELECT (SELECT count(*) || ' ' || sum(id) FROM cwa_a) AS a, (SELECT count(*) || ' ' || sum(id) FROM cwa_b) AS b, (SELECT count(*) FROM cwa_s) AS s; }
step place { SELECT sum((ctid::text::point)[1] * id) AS b FROM cwa_b; }
step dup { WITH gone AS (DELETE FROM cwa_a RETURNING *), kept AS (INSERT INTO cwa_b SELECT id % 4000, t FROM gone RETURNING id) SELECT count(*) FROM kept; }
step checks { WITH x AS (INSERT INTO cwa_c1 VALUES (1), (2) RETURNING id) INSERT INTO cwa_c2 SELECT id FROM x; }
step indexes { WITH x AS (INSERT INTO cwa_i1 VALUES (1), (2) RETURNING id) INSERT INTO cwa_i2 SELECT id FROM x; }
step generated { WITH x AS (INSERT INTO cwa_g1 VALUES (1), (2) RETURNING id) INSERT INTO cwa_g2 SELECT id FROM x; }
step triggers { WITH x AS (INSERT INTO cwa_t1 VALUES (1), (2) RETURNING id) INSERT INTO cwa_t2 SELECT id FROM x; }
step calls { WITH x AS (INSERT INTO cwa_n1 SELECT cwa_say('one', g), 0 FROM generate_series(1, 2) g RETURNING id) INSERT INTO cwa_n2 SELECT cwa_say('two', id), 0 FROM x; }
step sequence { WITH x AS (INSERT INTO cwa_n1 SELECT g, nextval('cwa_q') FROM generate_series(11, 13) g RETURNING id), y AS (INSERT INTO cwa_n2 SELECT id, nextval('cwa_q') FROM x RETURNING id) SELECT count(*) FROM y; }
step drawn { SELECT id, x.n, y.n FROM cwa_n1 x JOIN cwa_n2 y USING (id) ORDER BY id; }
step twice { WITH x AS (INSERT INTO cwa_n1 VALUES (21, 1), (22, 1), (23, 1) RETURNING id), y AS (INSERT INTO cwa_n1 SELECT id, 2 FROM x RETURNING id) SELECT count(*) FROM y; }
step order { SELECT id, n FROM cwa_n1 WHERE id > 20 ORDER BY ctid; }

session s2
step b2 { BEGIN; }
step u2 { UPDATE cwa_a SET t = 'changed', id = -id WHERE id IN (3, 4, 8995, 8996); DELETE FROM cwa_a WHERE id = 7; }
step c2 { COMMIT; }
step seen { SELECT * FROM cwa_b WHERE id IN (3, 7, 8995) OR t = 'changed' ORDER BY id; }

permutation fill move look place back look few look
permutation fill look dup look
permutation checks indexes generated triggers calls
permutation sequence drawn twice order
permutation fill b2 u2 move c2 seen look place
