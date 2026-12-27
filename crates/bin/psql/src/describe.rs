//! The \d family, \l, \dn, \df, \conninfo: catalog queries cribbed from
//! psql's describe.c (PostgreSQL 18) so titles, headers, row content and
//! footers match real psql. The GATE for this port diffs rendered output
//! against PGDG psql 18 byte-for-byte; keep any query change aligned with
//! describe.c.

//!
//! Names and definitions come in the client encoding. In here each of their
//! bytes stands as one `char` (`widen`), so that text can be put together with
//! format!, and `narrow` makes the bytes of it again on the way out.

use pgclient::{ExecStatus, PgConn, QueryResult};

use crate::commands::bool_word;
use crate::print::Table;
use crate::query::{check_connection, error_text, print_table, result_to_table};
use crate::{cancel, connect, log, narrow, print, put, widen, PsqlState, EXIT_BADCONN};

/// The failure was reported where it was met.
pub struct Reported;

type Done = Result<(), Reported>;

/// PSQLexec-alike: run one catalog query over the simple protocol; the
/// caller renders.
pub fn run(st: &mut PsqlState, sql: &str) -> Result<QueryResult, Reported> {
    let Some(conn) = st.conn.as_mut() else {
        log::error("You are currently not connected to a database.");
        return Err(Reported);
    };
    if let Some(hidden) = st.vars.get(&b"ECHO_HIDDEN"[..]) {
        let noexec = hidden.eq_ignore_ascii_case(b"noexec");
        if noexec || bool_word(hidden) == Some(true) {
            put([b"/******** QUERY *********/\n", &narrow(sql)[..], b"\n/************************/\n\n"].concat());
        }
        if noexec {
            return Err(Reported);
        }
    }
    let _cancellable = cancel::Cancellable::new(conn);
    let mut last = Err(Reported);
    if conn.send_query(narrow(sql)) {
        while let Ok(Some(r)) = conn.get_result() {
            match r.status {
                ExecStatus::Error => {
                    log::info(error_text(conn, &r, ""));
                    conn.drain();
                    last = Err(Reported);
                }
                // No query of these copies: a broken or malicious server, whose copy nobody would read.
                ExecStatus::CopyIn | ExecStatus::CopyOut | ExecStatus::CopyBoth => {
                    log::error("unexpected COPY result, aborting connection");
                    std::process::exit(EXIT_BADCONN);
                }
                _ => last = Ok(r),
            }
        }
    } else {
        log::info(conn.error_message());
    }
    check_connection(st);
    last
}

fn print_result(st: &PsqlState, r: QueryResult, title: &str) -> Done {
    print_table(&st.popt, &mut Table { title: Some(narrow(title)), ..result_to_table(r) });
    Ok(())
}

/// printTable over text put together in here.
fn print_text(st: &PsqlState, title: &str, headers: &[&str], cells: Vec<Vec<Option<String>>>, footers: Option<Vec<String>>) {
    let mut t = Table {
        title: Some(narrow(title)),
        headers: headers.iter().map(|h| narrow(h)).collect(),
        aligns: vec!['l'; headers.len()],
        cells: cells.into_iter().map(|row| row.into_iter().map(|c| c.map(|c| narrow(&c))).collect()).collect(),
        footers: footers.map(|fs| fs.iter().map(|f| narrow(f)).collect()),
    };
    print_table(&st.popt, &mut t);
}

fn cell(r: &QueryResult, i: usize, j: usize) -> String {
    cell_opt(r, i, j).unwrap_or_default()
}

/// None for a NULL, and for what the server left out of its answer.
fn cell_opt(r: &QueryResult, i: usize, j: usize) -> Option<String> {
    r.rows.get(i)?.get(j)?.as_ref().map(|b| widen(print::c_string(b)))
}

// ----------------------------------------------------- name pattern -> SQL

/// Port of validateSQLNamePattern (describe.c) and processSQLNamePattern
/// (fe_utils/string_utils.c): a shell-style pattern as conditions on the schema
/// and the name, without WHERE or AND. A pattern of more than `maxparts` names,
/// one that names another database or one the client encoding does not allow is
/// reported.
fn process_pattern(
    st: &PsqlState,
    pattern: Option<&[u8]>,
    schemavar: Option<&str>,
    namevar: &str,
    visibilityrule: Option<&str>,
    maxparts: usize,
) -> Result<Vec<String>, Reported> {
    let mut clauses = Vec::new();
    let mut parts = Vec::new();
    if let Some(p) = pattern {
        let refused = |why: &str| {
            log::error([why.as_bytes(), b": ", p].concat());
            Err(Reported)
        };
        let (dots, first) = dotted(p, st.popt.encoding);
        if dots >= maxparts {
            return refused("improper qualified name (too many dotted names)");
        }
        // Without a schema's variable C has no database name to compare.
        if maxparts > 1 && dots == maxparts - 1 && (schemavar.is_none() || first != connect::param(st, "dbname").as_bytes()) {
            return refused("cross-database references are not implemented");
        }
        parts = pattern_to_regexes(p, st.popt.encoding, if schemavar.is_some() { 3 } else { 1 });
    }
    let name = parts.pop();
    let schema = parts.pop();
    for (var, regex) in [(Some(namevar), name), (schemavar, schema.clone())] {
        let (Some(var), Some(regex)) = (var, regex) else { continue };
        if regex != b"^(.*)$" {
            // Bytes the encoding refuses are the server's to refuse: that ends a transaction, as C's literal does.
            let refused = st.conn.as_ref().is_some_and(|c| c.escape_literal(&regex).is_err());
            let literal = if refused {
                let mut invalid = [0; 2];
                wchar::pg_encoding_set_invalid(st.popt.encoding, &mut invalid);
                [b"'", &invalid[..], b"'"].concat()
            } else {
                st.escape_literal(&regex).ok_or(Reported)?
            };
            clauses.push(format!(
                "{var} OPERATOR(pg_catalog.~) {} COLLATE pg_catalog.default",
                widen(&literal)
            ));
        }
    }
    if schema.is_none() {
        clauses.extend(visibilityrule.map(str::to_string));
    }
    Ok(clauses)
}

/// patternToSQLRegex's dotcnt and left_literal: the dots outside of quotes, and
/// the name before the first one.
fn dotted(pattern: &[u8], encoding: i32) -> (usize, Vec<u8>) {
    let (mut dots, mut first, mut in_quotes) = (0, Vec::new(), false);
    let mut rest = pattern;
    while let Some(&c) = rest.first() {
        let mut len = 1;
        let mut text = &rest[..1];
        match c {
            b'"' if in_quotes && rest.get(1) == Some(&b'"') => len = 2,
            b'"' => (in_quotes, text) = (!in_quotes, b""),
            b'.' if !in_quotes => (dots, text) = (dots + 1, b""),
            _ => {
                len = (wchar::pg_encoding_mblen(encoding, rest).max(1) as usize).min(rest.len());
                text = &rest[..len];
            }
        }
        if dots == 0 {
            first.extend(text.iter().map(|b| if len > 1 || in_quotes { *b } else { b.to_ascii_lowercase() }));
        }
        rest = &rest[len..];
    }
    (dots, first)
}

/// patternToSQLRegex: an anchored regular expression for each of the pattern's
/// dotted parts, `max` at most; further dots stay in the last one.
fn pattern_to_regexes(pattern: &[u8], encoding: i32, max: usize) -> Vec<Vec<u8>> {
    let mut parts: Vec<Vec<u8>> = vec![b"^(".to_vec()];
    let mut in_quotes = false;
    let mut rest = pattern;
    while let Some(&c) = rest.first() {
        let count = parts.len();
        let part = parts.last_mut().expect("never empty");
        let mut len = 1;
        match c {
            b'"' if in_quotes && rest.get(1) == Some(&b'"') => {
                part.push(b'"');
                len = 2;
            }
            b'"' => in_quotes = !in_quotes,
            b'A'..=b'Z' if !in_quotes => part.push(c.to_ascii_lowercase()),
            b'*' if !in_quotes => part.extend_from_slice(b".*"),
            b'?' if !in_quotes => part.push(b'.'),
            b'.' if !in_quotes && count < max => {
                part.extend_from_slice(b")$");
                parts.push(b"^(".to_vec());
            }
            // Always taken for itself: identifiers may hold it.
            b'$' => part.extend_from_slice(b"\\$"),
            _ => {
                let special = in_quotes && b"|*+?()[]{}.^$\\".contains(&c);
                // "[]" is an array type's name rather than a bracket.
                if special || rest.starts_with(b"[]") {
                    part.push(b'\\');
                }
                len = (wchar::pg_encoding_mblen(encoding, rest).max(1) as usize).min(rest.len());
                part.extend_from_slice(&rest[..len]);
            }
        }
        rest = &rest[len..];
    }
    parts.last_mut().expect("never empty").extend_from_slice(b")$");
    parts
}

fn where_clause(clauses: &[String], extra_first: &str) -> String {
    let mut all: Vec<&str> = Vec::new();
    if !extra_first.is_empty() {
        all.push(extra_first);
    }
    for c in clauses {
        all.push(c);
    }
    if all.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", all.join("\n  AND "))
    }
}

// ------------------------------------------------------------------ \l

pub fn list_databases(st: &mut PsqlState, pattern: Option<&[u8]>, plus: bool) -> Done {
    let pat = process_pattern(st, pattern, None, "d.datname", None, 1)?;
    let mut sql = String::from(
        "SELECT\n  d.datname as \"Name\",\n  pg_catalog.pg_get_userbyid(d.datdba) as \"Owner\",\n  pg_catalog.pg_encoding_to_char(d.encoding) as \"Encoding\",\n  CASE d.datlocprovider WHEN 'b' THEN 'builtin' WHEN 'c' THEN 'libc' WHEN 'i' THEN 'icu' END AS \"Locale Provider\",\n  d.datcollate as \"Collate\",\n  d.datctype as \"Ctype\",\n  d.datlocale as \"Locale\",\n  d.daticurules as \"ICU Rules\",\n  CASE WHEN pg_catalog.array_length(d.datacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(d.datacl, E'\\n') END AS \"Access privileges\"",
    );
    if plus {
        // upstream f2d6cf880240 (18.6): psql: Allow pg_read_all_stats to see database size in \l+
        // (pg_database_size()'s rule; the role exists from PostgreSQL 10 on).
        let read_all_stats = if st.conn.as_ref().map_or(0, PgConn::server_version) >= 100000 {
            "       OR pg_catalog.pg_has_role('pg_read_all_stats', 'USAGE')\n"
        } else {
            ""
        };
        sql.push_str(",\n  CASE WHEN pg_catalog.has_database_privilege(d.datname, 'CONNECT')\n");
        sql.push_str(read_all_stats);
        sql.push_str(
            "       THEN pg_catalog.pg_size_pretty(pg_catalog.pg_database_size(d.datname))\n       ELSE 'No Access'\n  END as \"Size\",\n  t.spcname as \"Tablespace\",\n  pg_catalog.shobj_description(d.oid, 'pg_database') as \"Description\"",
        );
    }
    sql.push_str("\nFROM pg_catalog.pg_database d");
    if plus {
        sql.push_str("\n  JOIN pg_catalog.pg_tablespace t on d.dattablespace = t.oid");
    }
    if !pat.is_empty() {
        sql.push('\n');
        sql.push_str(&where_clause(&pat, ""));
    }
    sql.push_str("\nORDER BY 1;");
    let r = run(st, &sql)?;
    print_result(st, r, "List of databases")
}

// ------------------------------------------------------------------ \dn

pub fn list_schemas(st: &mut PsqlState, pattern: Option<&[u8]>, plus: bool) -> Done {
    let pat = process_pattern(st, pattern, None, "n.nspname", None, 2)?;
    let mut sql = String::from(
        "SELECT n.nspname AS \"Name\",\n  pg_catalog.pg_get_userbyid(n.nspowner) AS \"Owner\"",
    );
    if plus {
        sql.push_str(
            ",\n  pg_catalog.array_to_string(n.nspacl, E'\\n') AS \"Access privileges\",\n  pg_catalog.obj_description(n.oid, 'pg_namespace') AS \"Description\"",
        );
    }
    sql.push_str("\nFROM pg_catalog.pg_namespace n\n");
    let base = if pattern.is_some() {
        String::new()
    } else {
        "n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'".to_string()
    };
    sql.push_str(&where_clause(&pat, &base));
    sql.push_str("\nORDER BY 1;");
    let r = run(st, &sql)?;
    print_result(st, r, "List of schemas")
}

// --------------------------------------------------------- \dt \di \dv \ds

/// kinds: subset of "tivs" from the command letters.
pub fn list_relations(
    st: &mut PsqlState,
    kinds: &str,
    pattern: Option<&[u8]>,
    plus: bool,
) -> Done {
    let mut relkinds: Vec<&str> = Vec::new();
    if kinds.is_empty() || kinds.contains('t') {
        relkinds.extend(["'r'", "'p'"]);
        if pattern.is_some() {
            relkinds.push("'t'"); // TOAST tables
        }
    }
    if kinds.is_empty() || kinds.contains('v') {
        relkinds.extend(["'v'"]);
    }
    if kinds.is_empty() || kinds.contains('m') {
        relkinds.extend(["'m'"]);
    }
    if kinds.is_empty() || kinds.contains('s') {
        relkinds.extend(["'S'"]);
    }
    if kinds.contains('i') {
        relkinds.extend(["'i'", "'I'"]);
    }
    if kinds.is_empty() {
        relkinds.extend(["'f'"]);
    }

    let access_method = plus && (kinds.is_empty() || kinds.contains(['t', 'm', 'i'])) && !st.is_on("HIDE_TABLEAM");
    let mut sql = String::from(
        "SELECT n.nspname as \"Schema\",\n  c.relname as \"Name\",\n  CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'i' THEN 'index' WHEN 'S' THEN 'sequence' WHEN 't' THEN 'TOAST table' WHEN 'f' THEN 'foreign table' WHEN 'p' THEN 'partitioned table' WHEN 'I' THEN 'partitioned index' END as \"Type\",\n  pg_catalog.pg_get_userbyid(c.relowner) as \"Owner\"",
    );
    if kinds.contains('i') {
        sql.push_str(",\n  c2.relname as \"Table\"");
    }
    if plus {
        sql.push_str(
            ",\n  CASE c.relpersistence WHEN 'p' THEN 'permanent' WHEN 't' THEN 'temporary' WHEN 'u' THEN 'unlogged' END as \"Persistence\"",
        );
        if access_method {
            sql.push_str(",\n  am.amname as \"Access method\"");
        }
        sql.push_str(
            ",\n  pg_catalog.pg_size_pretty(pg_catalog.pg_table_size(c.oid)) as \"Size\",\n  pg_catalog.obj_description(c.oid, 'pg_class') as \"Description\"",
        );
    }
    sql.push_str("\nFROM pg_catalog.pg_class c\n     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace");
    if access_method {
        sql.push_str("\n     LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam");
    }
    if kinds.contains('i') {
        sql.push_str(
            "\n     LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid\n     LEFT JOIN pg_catalog.pg_class c2 ON i.indrelid = c2.oid",
        );
    }

    let mut base = format!("c.relkind IN ({})", relkinds.join(","));
    if pattern.is_none() {
        base.push_str(
            "\n      AND n.nspname <> 'pg_catalog'\n      AND n.nspname !~ '^pg_toast'\n      AND n.nspname <> 'information_schema'",
        );
    }
    let pat = process_pattern(
        st,
        pattern,
        Some("n.nspname"),
        "c.relname",
        Some("pg_catalog.pg_table_is_visible(c.oid)"),
        3,
    )?;
    sql.push('\n');
    sql.push_str(&where_clause(&pat, &base));
    sql.push_str("\nORDER BY 1,2;");

    let r = run(st, &sql)?;
    // Titles and not-found wording are per-kind (listTables in describe.c).
    let word = match kinds {
        "t" => "tables",
        "i" => "indexes",
        "v" => "views",
        "s" => "sequences",
        _ => "relations",
    };
    if r.rows.is_empty() && !st.quiet {
        let mut message = format!("Did not find any {word}").into_bytes();
        if let Some(p) = pattern {
            message.extend_from_slice(&[b" named \"", p, b"\""].concat());
        }
        message.push(b'.');
        log::error(message);
        return Ok(());
    }
    print_result(st, r, &format!("List of {word}"))
}

// ------------------------------------------------------------------ \df

pub fn list_functions(st: &mut PsqlState, pattern: Option<&[u8]>, plus: bool) -> Done {
    let mut sql = String::from(
        "SELECT n.nspname as \"Schema\",\n  p.proname as \"Name\",\n  pg_catalog.pg_get_function_result(p.oid) as \"Result data type\",\n  pg_catalog.pg_get_function_arguments(p.oid) as \"Argument data types\",\n CASE p.prokind\n  WHEN 'a' THEN 'agg'\n  WHEN 'w' THEN 'window'\n  WHEN 'p' THEN 'proc'\n  ELSE 'func'\n END as \"Type\"",
    );
    if plus {
        sql.push_str(
            ",\n CASE\n  WHEN p.provolatile = 'i' THEN 'immutable'\n  WHEN p.provolatile = 's' THEN 'stable'\n  WHEN p.provolatile = 'v' THEN 'volatile'\n END as \"Volatility\",\n CASE\n  WHEN p.proparallel = 'r' THEN 'restricted'\n  WHEN p.proparallel = 's' THEN 'safe'\n  WHEN p.proparallel = 'u' THEN 'unsafe'\n END as \"Parallel\",\n pg_catalog.pg_get_userbyid(p.proowner) as \"Owner\",\n CASE WHEN prosecdef THEN 'definer' ELSE 'invoker' END AS \"Security\",\n pg_catalog.array_to_string(p.proacl, E'\\n') AS \"Access privileges\",\n l.lanname as \"Language\",\n CASE WHEN l.lanname IN ('internal', 'c') THEN p.prosrc END as \"Internal name\",\n pg_catalog.obj_description(p.oid, 'pg_proc') as \"Description\"",
        );
    }
    sql.push_str("\nFROM pg_catalog.pg_proc p\n     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace");
    if plus {
        sql.push_str("\n     LEFT JOIN pg_catalog.pg_language l ON l.oid = p.prolang");
    }
    let mut base = String::new();
    if pattern.is_none() {
        base.push_str(
            "pg_catalog.pg_function_is_visible(p.oid)\n      AND n.nspname <> 'pg_catalog'\n      AND n.nspname <> 'information_schema'",
        );
    }
    let pat = process_pattern(
        st,
        pattern,
        Some("n.nspname"),
        "p.proname",
        if pattern.is_some() { Some("pg_catalog.pg_function_is_visible(p.oid)") } else { None },
        3,
    )?;
    sql.push('\n');
    sql.push_str(&where_clause(&pat, &base));
    sql.push_str("\nORDER BY 1, 2, 4;");
    let r = run(st, &sql)?;
    print_result(st, r, "List of functions")
}

// ------------------------------------------------------------------ \d

pub fn d_command(st: &mut PsqlState, pattern: Option<&[u8]>, plus: bool) -> Done {
    let Some(pattern) = pattern else {
        // \d with no argument = \dtvmsE ("List of relations").
        return list_relations(st, "", None, plus);
    };
    let pat = process_pattern(
        st,
        Some(pattern),
        Some("n.nspname"),
        "c.relname",
        Some("pg_catalog.pg_table_is_visible(c.oid)"),
        3,
    )?;
    let sql = format!(
        "SELECT c.oid,\n  n.nspname,\n  c.relname\nFROM pg_catalog.pg_class c\n     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n{}\nORDER BY 2, 3;",
        where_clause(&pat, "")
    );
    let r = run(st, &sql)?;
    if r.rows.is_empty() {
        if !st.quiet {
            log::error([b"Did not find any relation named \"", pattern, b"\"."].concat());
        }
        return Err(Reported);
    }
    // "This output looks confusing in expanded mode."
    let expanded = (std::mem::take(&mut st.popt.expanded), std::mem::take(&mut st.popt.auto));
    let done = (0..r.rows.len()).try_for_each(|i| describe_one(st, &cell(&r, i, 0), &cell(&r, i, 1), &cell(&r, i, 2), plus));
    (st.popt.expanded, st.popt.auto) = expanded;
    done
}

fn describe_one(
    st: &mut PsqlState,
    oid: &str,
    nsp: &str,
    name: &str,
    plus: bool,
) -> Done {
    // Basic relation info.
    let info = run(
        st,
        &format!(
            "SELECT c.relkind, c.relpersistence, c.relhasindex, c.relhasrules, c.relhastriggers, c.relrowsecurity, am.amname\nFROM pg_catalog.pg_class c\n LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam\nWHERE c.oid = '{oid}';"
        ),
    )?;
    if info.rows.is_empty() {
        return Ok(());
    }
    let relkind = cell(&info, 0, 0);

    match relkind.as_str() {
        "S" => return describe_sequence(st, oid, nsp, name),
        "i" | "I" => return describe_index(st, oid, nsp, name, &relkind),
        _ => {}
    }

    // Column list.
    let cols = run(
        st,
        &format!(
            "SELECT a.attname,\n  pg_catalog.format_type(a.atttypid, a.atttypmod),\n  (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid, true)\n   FROM pg_catalog.pg_attrdef d\n   WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum AND a.atthasdef),\n  a.attnotnull,\n  (SELECT c.collname FROM pg_catalog.pg_collation c, pg_catalog.pg_type t\n   WHERE c.oid = a.attcollation AND t.oid = a.atttypid AND a.attcollation <> t.typcollation) AS attcollation,\n  a.attidentity,\n  a.attgenerated\nFROM pg_catalog.pg_attribute a\nWHERE a.attrelid = '{oid}' AND a.attnum > 0 AND NOT a.attisdropped\nORDER BY a.attnum;"
        ),
    )?;

    let title_kind = match relkind.as_str() {
        "r" => "Table",
        "v" => "View",
        "m" => "Materialized view",
        "f" => "Foreign table",
        "p" => "Partitioned table",
        "t" => "TOAST table",
        _ => "Table",
    };
    let title = format!("{title_kind} \"{nsp}.{name}\"");

    let mut cells: Vec<Vec<Option<String>>> = Vec::new();
    for i in 0..cols.rows.len() {
        let colname = cell(&cols, i, 0);
        let typ = cell(&cols, i, 1);
        let default = cell_opt(&cols, i, 2);
        let notnull = cell(&cols, i, 3) == "t";
        let collation = cell_opt(&cols, i, 4);
        let identity = cell(&cols, i, 5);
        let generated = cell(&cols, i, 6);
        let default_disp = if generated == "s" {
            Some(format!("generated always as ({}) stored", default.clone().unwrap_or_default()))
        } else if generated == "v" {
            Some(format!("generated always as ({})", default.clone().unwrap_or_default()))
        } else if identity == "a" {
            Some("generated always as identity".to_string())
        } else if identity == "d" {
            Some("generated by default as identity".to_string())
        } else {
            default
        };
        cells.push(vec![
            Some(colname),
            Some(typ),
            collation,
            Some(if notnull { "not null".into() } else { String::new() }),
            default_disp,
        ]);
    }

    let mut footers: Vec<String> = Vec::new();

    if matches!(relkind.as_str(), "r" | "p" | "m") {
        // Indexes.
        let idx = run(
            st,
            &format!(
                "SELECT c2.relname, i.indisprimary, i.indisunique, i.indisclustered, i.indisvalid,\n  pg_catalog.pg_get_indexdef(i.indexrelid, 0, true),\n  pg_catalog.pg_get_constraintdef(con.oid, true),\n  contype, condeferrable, condeferred, i.indisreplident, c2.reltablespace, con.conperiod\nFROM pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_index i\n  LEFT JOIN pg_catalog.pg_constraint con ON (conrelid = i.indrelid AND conindid = i.indexrelid AND contype IN ('p','u','x'))\nWHERE c.oid = '{oid}' AND c.oid = i.indrelid AND i.indexrelid = c2.oid\nORDER BY i.indisprimary DESC, c2.relname;"
            ),
        )?;
        if !idx.rows.is_empty() {
            footers.push("Indexes:".to_string());
            for i in 0..idx.rows.len() {
                let iname = cell(&idx, i, 0);
                let isprimary = cell(&idx, i, 1) == "t";
                let isunique = cell(&idx, i, 2) == "t";
                let indexdef = cell(&idx, i, 5);
                let contype = cell(&idx, i, 7);
                let mut line = format!("    \"{iname}\"");
                if isprimary {
                    line.push_str(" PRIMARY KEY,");
                } else if isunique {
                    if contype == "u" {
                        line.push_str(" UNIQUE CONSTRAINT,");
                    } else {
                        line.push_str(" UNIQUE,");
                    }
                }
                // Strip "CREATE [UNIQUE] INDEX name ON table USING " prefix.
                let tail = indexdef.split_once(" USING ").map(|x| x.1).unwrap_or(&indexdef);
                line.push(' ');
                line.push_str(tail);
                footers.push(line);
            }
        }
        // Check constraints.
        let checks = run(
            st,
            &format!(
                "SELECT r.conname, pg_catalog.pg_get_constraintdef(r.oid, true)\nFROM pg_catalog.pg_constraint r\nWHERE r.conrelid = '{oid}' AND r.contype = 'c'\nORDER BY 1;"
            ),
        )?;
        if !checks.rows.is_empty() {
            footers.push("Check constraints:".to_string());
            for i in 0..checks.rows.len() {
                footers.push(format!("    \"{}\" {}", cell(&checks, i, 0), cell(&checks, i, 1)));
            }
        }
        // Foreign keys.
        let fks = run(
            st,
            &format!(
                "SELECT conname, pg_catalog.pg_get_constraintdef(oid, true)\nFROM pg_catalog.pg_constraint\nWHERE conrelid = '{oid}' AND contype = 'f'\nORDER BY 1;"
            ),
        )?;
        if !fks.rows.is_empty() {
            footers.push("Foreign-key constraints:".to_string());
            for i in 0..fks.rows.len() {
                footers.push(format!("    \"{}\" {}", cell(&fks, i, 0), cell(&fks, i, 1)));
            }
        }
        // Referenced by.
        let refs = run(
            st,
            &format!(
                "SELECT conname, conrelid::pg_catalog.regclass AS ontable,\n       pg_catalog.pg_get_constraintdef(oid, true)\nFROM pg_catalog.pg_constraint\nWHERE confrelid = '{oid}' AND contype = 'f'\nORDER BY conname;"
            ),
        )?;
        if !refs.rows.is_empty() {
            footers.push("Referenced by:".to_string());
            for i in 0..refs.rows.len() {
                footers.push(format!(
                    "    TABLE \"{}\" CONSTRAINT \"{}\" {}",
                    cell(&refs, i, 1),
                    cell(&refs, i, 0),
                    cell(&refs, i, 2)
                ));
            }
        }
    }

    if relkind == "v" && plus {
        let def = run(
            st,
            &format!("SELECT pg_catalog.pg_get_viewdef('{oid}'::pg_catalog.oid, true);"),
        )?;
        if !def.rows.is_empty() {
            footers.push("View definition:".to_string());
            for l in cell(&def, 0, 0).lines() {
                footers.push(format!(" {l}"));
            }
        }
    }

    let headers = ["Column", "Type", "Collation", "Nullable", "Default"];
    print_text(st, &title, &headers, cells, Some(footers));
    Ok(())
}

fn describe_sequence(st: &mut PsqlState, oid: &str, nsp: &str, name: &str) -> Done {
    let r = run(
        st,
        &format!(
            "SELECT pg_catalog.format_type(seqtypid, NULL) AS \"Type\",\n       seqstart AS \"Start\",\n       seqmin AS \"Minimum\",\n       seqmax AS \"Maximum\",\n       seqincrement AS \"Increment\",\n       CASE WHEN seqcycle THEN 'yes' ELSE 'no' END AS \"Cycles?\",\n       seqcache AS \"Cache\"\nFROM pg_catalog.pg_sequence\nWHERE seqrelid = '{oid}';"
        ),
    )?;
    let mut t = result_to_table(r);
    t.title = Some(narrow(&format!("Sequence \"{nsp}.{name}\"")));
    // Owned-by footer.
    let owned = run(
        st,
        &format!(
            "SELECT pg_catalog.quote_ident(nspname) || '.' ||\n       pg_catalog.quote_ident(relname) || '.' ||\n       pg_catalog.quote_ident(attname),\n       d.deptype\nFROM pg_catalog.pg_class c\nINNER JOIN pg_catalog.pg_depend d ON c.oid=d.refobjid\nINNER JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace\nINNER JOIN pg_catalog.pg_attribute a ON (a.attrelid=c.oid AND a.attnum=d.refobjsubid)\nWHERE d.classid='pg_catalog.pg_class'::pg_catalog.regclass\n  AND d.refclassid='pg_catalog.pg_class'::pg_catalog.regclass\n  AND d.objid='{oid}'\n  AND d.deptype IN ('a', 'i')"
        ),
    )?;
    let mut footers = Vec::new();
    if !owned.rows.is_empty() {
        footers.push(narrow(&format!("Owned by: {}", cell(&owned, 0, 0))));
    }
    t.footers = Some(footers);
    print_table(&st.popt, &mut t);
    Ok(())
}

fn describe_index(
    st: &mut PsqlState,
    oid: &str,
    nsp: &str,
    name: &str,
    relkind: &str,
) -> Done {
    let meta = run(
        st,
        &format!(
            "SELECT i.indisunique, i.indisprimary, i.indisclustered, i.indisvalid, am.amname,\n  c2.relname,\n  n2.nspname,\n  i.indnkeyatts\nFROM pg_catalog.pg_index i, pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_am am, pg_catalog.pg_namespace n2\nWHERE i.indexrelid = c.oid AND c.oid = '{oid}' AND c.relam = am.oid\n  AND i.indrelid = c2.oid AND c2.relnamespace = n2.oid;"
        ),
    )?;
    if meta.rows.is_empty() {
        return Ok(());
    }
    let isunique = cell(&meta, 0, 0) == "t";
    let isprimary = cell(&meta, 0, 1) == "t";
    let amname = cell(&meta, 0, 4);
    let tabname = cell(&meta, 0, 5);
    let tabnsp = cell(&meta, 0, 6);
    let nkey: usize = cell(&meta, 0, 7).parse().unwrap_or(0);

    let cols = run(
        st,
        &format!(
            "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnum,\n  pg_catalog.pg_get_indexdef(a.attrelid, a.attnum, TRUE) AS indexdef\nFROM pg_catalog.pg_attribute a\nWHERE a.attrelid = '{oid}' AND a.attnum > 0 AND NOT a.attisdropped\nORDER BY a.attnum;"
        ),
    )?;
    let mut cells = Vec::new();
    for i in 0..cols.rows.len() {
        let attnum: usize = cell(&cols, i, 2).parse().unwrap_or(0);
        cells.push(vec![
            Some(cell(&cols, i, 0)),
            Some(cell(&cols, i, 1)),
            Some(if attnum <= nkey { "yes".into() } else { "no".into() }),
            Some(cell(&cols, i, 3)),
        ]);
    }
    let kindword = if relkind == "I" { "Partitioned index" } else { "Index" };
    let mut qual = String::new();
    if isprimary {
        qual.push_str("primary key, ");
    } else if isunique {
        qual.push_str("unique, ");
    }
    let footer = format!("{qual}{amname}, for table \"{tabnsp}.{tabname}\"");
    let title = format!("{kindword} \"{nsp}.{name}\"");
    print_text(st, &title, &["Column", "Type", "Key?", "Definition"], cells, Some(vec![footer]));
    Ok(())
}

// ------------------------------------------------------------- \conninfo

pub fn conninfo(st: &mut PsqlState) {
    // PG18's tabular \conninfo (exec_command_conninfo, command.c).
    let Some(conn) = st.conn.as_ref() else {
        println!("You are currently not connected to a database.");
        return;
    };
    let (host, port) = conn.senderinfo();
    let addr = conn.host_addr();
    let mut rows: Vec<(&str, String)> = Vec::new();
    rows.push(("Database", connect::param(st, "dbname").into()));
    rows.push(("Client User", connect::param(st, "user").into()));
    match (host.starts_with(['/', '@']), addr) {
        // A host address given beside a socket directory overrides it.
        (true, Some(a)) => rows.push(("Host Address", a)),
        (true, None) => rows.push(("Socket Directory", host)),
        (false, a) => {
            let a = a.filter(|a| *a != host);
            rows.push(("Host", host));
            rows.extend(a.map(|a| ("Host Address", a)));
        }
    }
    rows.push(("Server Port", port.to_string()));
    rows.push(("Options", connect::param(st, "options").into()));
    rows.push(("Protocol Version", "3.0".into()));
    rows.push(("Password Used", conn.used_password().to_string()));
    rows.push(("GSSAPI Authenticated", "false".into()));
    rows.push(("Backend PID", conn.backend_pid().to_string()));
    let ssl = conn.ssl_info();
    rows.push(("SSL Connection", ssl.is_some().to_string()));
    if let Some(i) = ssl {
        rows.push(("SSL Library", "OpenSSL".into()));
        rows.push(("SSL Protocol", i.protocol));
        rows.push(("SSL Key Bits", i.key_bits.to_string()));
        rows.push(("SSL Cipher", i.cipher));
        rows.push(("SSL Compression", "false".into()));
        rows.push(("ALPN", if i.alpn.is_empty() { "none".into() } else { i.alpn }));
    }
    for (label, name) in [("Superuser", "is_superuser"), ("Hot Standby", "in_hot_standby")] {
        rows.push((label, conn.parameter_status(name).unwrap_or("unknown").into()));
    }
    let cells = rows.into_iter().map(|(a, b)| vec![Some(a.into()), Some(widen(b.as_bytes()))]).collect();
    print_text(st, "Connection Information", &["Parameter", "Value"], cells, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regexes(pattern: &str, max: usize) -> Vec<String> {
        let parts = pattern_to_regexes(pattern.as_bytes(), wchar::PG_UTF8, max);
        parts.into_iter().map(|p| String::from_utf8(p).unwrap()).collect()
    }

    #[test]
    fn a_pattern_s_dots_are_counted_outside_of_quotes() {
        let of = |pattern: &str| {
            let (dots, first) = dotted(pattern.as_bytes(), wchar::PG_UTF8);
            (dots, String::from_utf8(first).unwrap())
        };
        assert_eq!(of("Db.Public.pay"), (2, "db".into()));
        assert_eq!(of("\"D.\"\"b\".x"), (1, "D.\"b".into()));
        assert_eq!(of("pay"), (0, "pay".into()));
        assert_eq!(of("a.b.c.d").0, 3);
    }

    #[test]
    fn patterns_become_anchored_regular_expressions() {
        assert_eq!(regexes("Foo*.b?r", 3), ["^(foo.*)$", "^(b.r)$"]);
        assert_eq!(regexes("\"A.b\"\"*\\\"", 3), ["^(A\\.b\"\\*\\\\)$"]);
        assert_eq!(regexes("a|b$ int[]", 3), ["^(a|b\\$ int\\[])$"]);
        assert_eq!(regexes("a.b", 1), ["^(a.b)$"]);
        assert_eq!(pattern_to_regexes(b"\x83\x5c", wchar::PG_SJIS, 1), [b"^(\x83\x5c)$"]);
    }
}
