# The first groups of a DISTINCT or GROUP BY under ORDER BY .. LIMIT, read by a later part of the plan while another part runs between
# the two (an arm of a UNION, a subquery run again).

setup
{
 CREATE TABLE tg_t (id int, x text, n numeric(10,2), g int);
 INSERT INTO tg_t SELECT i, 'x' || i % 9, i * 1.5, i % 4 + 1 FROM generate_series(1, 20) i;
 CREATE TABLE tg_o (id int);
 INSERT INTO tg_o VALUES (3), (12), (NULL), (1);
}
setup		{ ANALYZE tg_t; ANALYZE tg_o; }

teardown	{ DROP TABLE tg_t, tg_o; }

session s1
step distinct	{ SELECT o.id, (SELECT count(*) FROM ((SELECT id, x, n, 5 AS g FROM tg_t) UNION (SELECT DISTINCT id, x, n, g FROM tg_t ORDER BY 1, 2, 3, 4 LIMIT 3)) q WHERE id < o.id) AS n FROM tg_o o ORDER BY 1; }
step first	{ SELECT o.id, (SELECT count(*) FROM ((SELECT DISTINCT id, x, n, g FROM tg_t ORDER BY 1, 2, 3, 4 LIMIT 3) UNION (SELECT id, x, n, 5 FROM tg_t)) q WHERE id < o.id) AS n FROM tg_o o ORDER BY 1; }
step grouped	{ SELECT o.id, (SELECT string_agg(concat_ws('/', id, x, n, g), ',' ORDER BY id, g) FROM ((SELECT id, x, n, 5 AS g FROM tg_t WHERE id < 6) UNION (SELECT id, x, n, max(g) FROM tg_t GROUP BY 1, 2, 3 ORDER BY 1, 2, 3 LIMIT 3)) q WHERE id < o.id) AS s FROM tg_o o ORDER BY 1; }
step nested	{ SELECT o.id, (SELECT count(*) FROM ((SELECT id, x, n, (SELECT max(id) FROM tg_t b WHERE b.g = a.g) AS g FROM tg_t a) UNION (SELECT * FROM (SELECT id, x, n, g FROM tg_t UNION SELECT id, 'o', 1, 2 FROM tg_o) z ORDER BY 1, 2, 3, 4 LIMIT 3)) q WHERE id < o.id) AS n FROM tg_o o ORDER BY 1; }

permutation distinct first grouped nested
