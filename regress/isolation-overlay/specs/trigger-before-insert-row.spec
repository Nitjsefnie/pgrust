# The row that a BEFORE INSERT trigger returned is stored as the trigger left it: its stored generated column is
# computed after the trigger, its indexes, checks and RETURNING read the row that is stored, and a row wide enough goes
# out of line.

setup
{
 CREATE TABLE tbi_g (id int PRIMARY KEY, a int, b int GENERATED ALWAYS AS (a * 2) STORED, c text, CHECK (b <> 26));
 CREATE TABLE tbi_p (id int, gone int, t text, d text DEFAULT 'dflt');
 ALTER TABLE tbi_p DROP COLUMN gone;
 ALTER TABLE tbi_p ADD COLUMN z int DEFAULT 7;
 ALTER TABLE tbi_p ALTER COLUMN t SET STORAGE EXTERNAL;
 CREATE INDEX tbi_p_t ON tbi_p (left(t, 9));
 CREATE INDEX tbi_g_b ON tbi_g (b);
 CREATE FUNCTION tbi_gf() RETURNS trigger LANGUAGE plpgsql AS
  $$ BEGIN new.a := new.a + 10; new.c := coalesce(new.b::text, 'not yet'); RETURN new; END $$;
 CREATE FUNCTION tbi_pf() RETURNS trigger LANGUAGE plpgsql AS
  $$ BEGIN IF new.id = 2 THEN RETURN NULL; END IF; new.t := 'row ' || new.id || repeat(md5(new.id::text), new.id * 50); RETURN new; END $$;
 CREATE TRIGGER tbi_gt BEFORE INSERT ON tbi_g FOR EACH ROW EXECUTE FUNCTION tbi_gf();
 CREATE TRIGGER tbi_pt BEFORE INSERT ON tbi_p FOR EACH ROW EXECUTE FUNCTION tbi_pf();
}

teardown { DROP TABLE tbi_g, tbi_p; DROP FUNCTION tbi_gf(), tbi_pf(); }

session s
setup { SET enable_seqscan = off; }
step gen { INSERT INTO tbi_g (id, a) VALUES (1, 1), (2, 2) RETURNING *; }
step again { INSERT INTO tbi_g (id, a) VALUES (2, 5), (4, 4) ON CONFLICT (id) DO UPDATE SET a = excluded.a RETURNING *; }
step check { INSERT INTO tbi_g (id, a) VALUES (3, 3); }
step byb { SELECT * FROM tbi_g WHERE b > 0 ORDER BY b; }
step plain { INSERT INTO tbi_p (id) SELECT generate_series(1, 4) RETURNING id, left(t, 9) AS t, length(t), d, z, ctid, tableoid::regclass; }
step byt { SELECT id, length(t), md5(t), d, z FROM tbi_p WHERE left(t, 9) >= 'row' ORDER BY left(t, 9); }

permutation gen again check byb plain byt
