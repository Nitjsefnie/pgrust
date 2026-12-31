# A subquery in the select list or the filter over rows a server keeps in a store of its own: JSON_TABLE,
# XMLTABLE and the transition table of a statement trigger.

setup
{
  CREATE TABLE known (id int, k int);
  INSERT INTO known SELECT g, g % 90 FROM generate_series(1, 900) g;
  CREATE INDEX known_k ON known (k);
  CREATE TABLE feed (id int);
  CREATE TABLE seen (id int, top int, late bool);
  CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $$
  BEGIN
    INSERT INTO seen SELECT n.id, (SELECT max(id) FROM known WHERE k = n.id), n.id NOT IN (SELECT k FROM known WHERE id > 850)
      FROM fresh n WHERE EXISTS (SELECT FROM known WHERE k = n.id * 30) OR n.id NOT IN (SELECT id FROM known WHERE k > 3);
    RETURN NULL;
  END $$;
  CREATE TRIGGER note AFTER INSERT ON feed REFERENCING NEW TABLE AS fresh FOR EACH STATEMENT EXECUTE FUNCTION note();
}

setup { VACUUM ANALYZE known; }

teardown
{
  DROP TABLE known, feed, seen;
  DROP FUNCTION note();
}

session s1
step fired  { INSERT INTO feed SELECT g FROM generate_series(1, 5) g; SELECT * FROM seen ORDER BY id; }
step json   { SELECT g, (SELECT max(id) FROM known WHERE k = g), EXISTS (SELECT FROM known WHERE k = g * 40) FROM json_table('[1, 2, 3, 200]', '$[*]' COLUMNS (g int PATH '$')) j; }
step notin  { SELECT g FROM json_table('[1, 2, 3, 85, 200]', '$[*]' COLUMNS (g int PATH '$')) j WHERE g = 200 OR g NOT IN (SELECT k FROM known WHERE id % 2 = 0); }
step xml    { SELECT g FROM xmltable('/r/a' PASSING '<r><a>1</a><a>2</a><a>200</a></r>' COLUMNS g int PATH '.') x WHERE g = 200 OR EXISTS (SELECT FROM known WHERE k = g AND id > 811); }
step each   { SELECT o.k, g, g NOT IN (SELECT id FROM known WHERE k > 2) FROM (VALUES (1), (2)) o(k), json_table(jsonb_build_array(o.k, o.k + 1), '$[*]' COLUMNS (g int PATH '$')) j ORDER BY 1, 2; }

permutation fired json notin xml each
