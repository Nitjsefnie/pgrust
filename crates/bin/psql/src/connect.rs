//! Connections, all of them libpq's as crates/interfaces/pgclient has it:
//! startup.c's first one and command.c's \\connect.

use std::io::IsTerminal;

use pgclient::{is_connection_string, opt, parse_conninfo, PgConn, WaitEvents};

use crate::{cancel, describe, log, sprompt, PsqlState};

/// pgclient takes parameters as UTF-8; other bytes are refused, not changed.
pub const NOT_UTF8: &str = "connection parameters must be valid UTF-8";

type Options = Vec<(String, String)>;

/// Connects with `params` (with `expand_dbname`, a dbname may be a connection
/// string) and asks for a password as startup.c:240 and command.c:4156 do:
/// first with -W, for `user` where that is known, else once the server wants
/// one and there is none.
pub fn open(
    st: &PsqlState,
    params: &[(&str, Option<&str>)],
    expand_dbname: bool,
    user: Option<&str>,
) -> Result<PgConn, String> {
    let ask = |user: Option<&str>| {
        let prompt = match user.filter(|u| !u.is_empty()) {
            Some(u) => format!("Password for user {u}: "),
            None => "Password: ".into(),
        };
        // Ctrl-C gives the attempt up without a word.
        let password = sprompt::password(&prompt, &st.stdin).ok_or_else(String::new)?;
        String::from_utf8(password).map_err(|_| NOT_UTF8.to_string())
    };
    let encoding = terminal_encoding(st);
    let params = &[params, &[("client_encoding", encoding.as_deref())][..]].concat();
    // The password asked for replaces an old one, not a connection string's.
    let resolve = |password: &str| {
        let others = params.iter().copied().filter(|(k, _)| *k != "password");
        let params: Vec<_> = std::iter::once(("password", Some(password))).chain(others).collect();
        pgclient::resolve_params(&params, expand_dbname)
    };
    if st.ask_password == Some(true) {
        return connect(st, resolve(&ask(user)?)?);
    }
    let opts = pgclient::resolve_params(params, expand_dbname)?;
    let real_user = pgclient::resolve_user(&opts);
    match connect(st, opts) {
        Err(e) if st.ask_password.is_none() && e.ends_with(pgclient::NO_PASSWORD_SUPPLIED) => {
            connect(st, resolve(&ask(Some(&real_user))?)?)
        }
        r => r,
    }
}

/// "auto", which startup.c:271 and command.c:4173 ask for on a terminal
/// unless PGCLIENTENCODING is set: the encoding of the user's locale. Whatever
/// the database holds then reaches the terminal in characters it knows.
fn terminal_encoding(st: &PsqlState) -> Option<String> {
    if !st.stdin_is_tty || !std::io::stdout().is_terminal() || std::env::var_os("PGCLIENTENCODING").is_some() {
        return None;
    }
    let set = |name: &&str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().find_map(set).unwrap_or_else(|| "C".into());
    // A locale the system does not have leaves C's setlocale at "C".
    let id = pg_locale::pg_get_encoding_from_locale(Some(&locale), false).ok()?;
    Some(mbutils::pg_encoding_to_char(id.max(wchar::PG_SQL_ASCII)).to_string())
}

/// PQconnectdb or, on the --fd-wire transport, a session over its descriptors.
fn connect(st: &PsqlState, opts: Options) -> Result<PgConn, String> {
    let conn = match st.fd_transport {
        Some((rfd, wfd)) => pgclient::connect_pipe(rfd, wfd, opts),
        None => cancel::connecting(|| {
            pgclient::connect_resolved(opts, None, WaitEvents { connect: 0, receive: 0 })
        }),
    };
    if cancel::pressed() {
        return Err(String::new()); // given up without a word
    }
    let mut conn = conn.map_err(|e| format!("{e:?}"))??;
    conn.set_notice_processor(|notice| log::info(notice));
    Ok(conn)
}

fn open_with(st: &PsqlState, opts: &Options, user: Option<&str>) -> Result<PgConn, String> {
    let params: Vec<_> = opts.iter().map(|(k, v)| (k.as_str(), Some(v.as_str()))).collect();
    open(st, &params, false, user)
}

/// exec_command_password: the new password is typed twice without echo and
/// leaves this process as its hash only. false = it was not changed.
pub fn change_password(st: &mut PsqlState, user: Option<Vec<u8>>) -> bool {
    // Without a name it still asks: what is typed for a password must not be read as a statement.
    let Some(user) = user.or_else(|| {
        let r = describe::run(st, "SELECT CURRENT_USER").ok()?;
        Some(r.rows.into_iter().next().and_then(|row| row.into_iter().next()?).unwrap_or_default())
    }) else {
        return false;
    };
    let prompt = format!("Enter new password for user \"{}\": ", String::from_utf8_lossy(&user));
    let Some(first) = sprompt::password(&prompt, &st.stdin) else { return false };
    let Some(second) = sprompt::password("Enter it again: ", &st.stdin) else { return false };
    if first != second {
        log::error("Passwords didn't match.");
        return false;
    }
    let Some(conn) = st.conn.as_mut() else {
        log::error("You are currently not connected to a database.");
        return false;
    };
    let changed = conn.change_password(&user, &first);
    if let Err(e) = &changed {
        log::info(e);
    }
    changed.is_ok()
}

/// PQdb, PQuser and the like: an option of the last connection.
pub fn param<'a>(st: &'a PsqlState, key: &str) -> &'a str {
    opt(&st.conninfo, key).unwrap_or("")
}

/// The options to connect with (do_connect, command.c:3930): the last
/// connection's when `reuse`, replaced by what the command gives. Its
/// password goes along only while user, host and port stay the same.
fn connect_options(old: &Options, dbname: Option<&str>, others: [(&str, Option<&str>); 3]) -> Result<Options, String> {
    let mut given: Options =
        others.iter().filter_map(|(k, v)| Some((k.to_string(), v.as_ref()?.to_string()))).collect();
    match dbname {
        Some(d) if is_connection_string(d) => given = parse_conninfo(d)?,
        Some(d) => given.push(("dbname".into(), d.into())),
        None => {}
    }
    let changed = |key: &str| opt(&given, key).is_some_and(|v| opt(old, key) != Some(v));
    let drop_password = ["user", "host", "hostaddr", "port"].iter().any(|k| changed(k));
    let drop_hostaddr = others[1].1.is_some() && changed("host");
    let mut new = old.clone();
    new.retain(|(k, _)| {
        opt(&given, k).is_none() && !(k == "password" && drop_password) && !(k == "hostaddr" && drop_hostaddr)
    });
    new.append(&mut given);
    Ok(new)
}

/// A \\connect that failed before it reached a server: an interactive session
/// keeps the old connection, a script is left with none, nor anything to re-use.
pub fn not_connected(st: &mut PsqlState, why: &str) -> bool {
    log::error(why);
    if !st.interactive {
        st.conn = None;
        st.conninfo.clear();
        unsync_variables(st);
    } else if st.conn.is_some() {
        log::info("Previous connection kept");
    }
    false
}

/// do_connect. false = it failed: an interactive session keeps the old
/// connection, a script is left with none, nor anything to re-use.
pub fn reconnect(st: &mut PsqlState, reuse: Option<bool>, args: [Option<String>; 4]) -> bool {
    let [dbname, user, host, port] = &args;
    let conn_string = dbname.as_deref().is_some_and(is_connection_string);
    if conn_string && (user.is_some() || host.is_some() || port.is_some()) {
        log::error("Do not give user, host, or port separately when using a connection string");
        return false;
    }
    let reuse = reuse.unwrap_or(!conn_string);
    if reuse && st.conninfo.is_empty() {
        log::error("No database connection exists to re-use parameters from");
        return false;
    }
    let old = if reuse { st.conninfo.clone() } else { Options::new() };
    let others = [("user", user.as_deref()), ("host", host.as_deref()), ("port", port.as_deref())];
    let mut opts = match connect_options(&old, dbname.as_deref(), others) {
        Ok(o) => o,
        Err(e) => return not_connected(st, &e),
    };
    opts.retain(|(k, _)| k != "fallback_application_name");
    opts.push(("fallback_application_name".into(), st.progname.clone()));

    // One pair of descriptors carries one session, and its server is started
    // anew for the next: there the old session ends before the new one asks.
    let had_conn = st.conn.is_some();
    let old_server = st.conn.as_ref().map(PgConn::senderinfo);
    if st.fd_transport.is_some() {
        st.conn = None;
    }
    let conn = match open_with(st, &opts, user.as_deref()) {
        Ok(c) => c,
        Err(e) if st.interactive => {
            if !e.is_empty() {
                log::info(e);
            }
            if had_conn && st.fd_transport.is_some() {
                match open_with(st, &st.conninfo, None) {
                    Ok(c) => st.conn = Some(c),
                    Err(e) => log::error(format!("\\connect: {e}")),
                }
            }
            if st.conn.is_some() {
                log::info("Previous connection kept");
            }
            return false;
        }
        Err(e) => return not_connected(st, &format!("\\connect: {e}")),
    };
    adopt(st, conn);
    if !st.quiet {
        let conn = st.conn.as_ref().expect("just connected");
        let (host, port) = conn.senderinfo();
        let mut line =
            format!("You are now connected to database \"{}\" as user \"{}\"", param(st, "dbname"), param(st, "user"));
        if old_server != Some((host.clone(), port)) {
            let addr = conn.host_addr();
            line += &match (host.starts_with(['/', '@']), addr) {
                (true, None) => format!(" via socket in \"{host}\""),
                (true, Some(a)) => format!(" on address \"{a}\""),
                (false, Some(a)) if a != host => format!(" on host \"{host}\" (address \"{a}\")"),
                (false, _) => format!(" on host \"{host}\""),
            };
            line += &format!(" at port \"{port}\"");
        }
        println!("{line}.");
    }
    true
}

/// The session goes on over `conn`; the connection it replaces is closed.
pub fn adopt(st: &mut PsqlState, conn: PgConn) {
    // connectOptions2: an empty user is the system's, an empty database the user's.
    let user = pgclient::resolve_user(conn.conn_options());
    let dbname = opt(conn.conn_options(), "dbname").filter(|d| !d.is_empty()).unwrap_or(&user).to_string();
    st.conninfo = conn.conn_options().iter().filter(|(k, _)| k != "user" && k != "dbname").cloned().collect();
    st.conninfo.extend([("user".to_string(), user), ("dbname".to_string(), dbname)]);
    let mut conn = conn;
    let (verbosity, context) = st.show_errors();
    conn.set_show_errors(verbosity, context);
    st.popt.encoding = conn.client_encoding_id();
    sync_variables(st, &conn);
    st.conn = Some(conn);
    print_ssl_info(st);
}

/// UnsyncVariables: what no connection stands behind is not told.
pub fn unsync_variables(st: &mut PsqlState) {
    for name in ["DBNAME", "SERVICE", "USER", "HOST", "PORT", "ENCODING", "SERVER_VERSION_NAME", "SERVER_VERSION_NUM"] {
        st.vars.remove(name.as_bytes());
    }
}

/// PQreset and what CheckConnection does behind it: the lost connection is made
/// again as it was, without a question. false = there is none now.
pub fn reset(st: &mut PsqlState) -> bool {
    st.conn = None;
    let ask = st.ask_password.replace(false);
    let conn = if st.fd_transport.is_some() { Err(String::new()) } else { cancel::fresh(|| open_with(st, &st.conninfo, None)) };
    st.ask_password = ask;
    match conn {
        Ok(conn) => {
            eprintln!("Succeeded.");
            adopt(st, conn);
        }
        Err(_) => {
            eprintln!("Failed.");
            unsync_variables(st);
        }
    }
    st.conn.is_some()
}

/// SyncVariables.
fn sync_variables(st: &mut PsqlState, conn: &PgConn) {
    let version = conn.parameter_status("server_version").unwrap_or("").to_string();
    let encoding = mbutils::pg_encoding_to_char(st.popt.encoding).to_string();
    let (host, port) = conn.senderinfo();
    let (dbname, user) = (param(st, "dbname").to_string(), param(st, "user").to_string());
    for (name, value) in [("DBNAME", dbname), ("USER", user), ("HOST", host), ("PORT", port.to_string())] {
        st.tell(name, value);
    }
    match opt(&st.conninfo, "service").map(str::to_string) {
        Some(service) => st.tell("SERVICE", service),
        None => drop(st.vars.remove(&b"SERVICE"[..])),
    }
    st.tell("ENCODING", encoding);
    st.tell("SERVER_VERSION_NUM", version_num(&version).to_string());
    st.tell("SERVER_VERSION_NAME", version);
}

/// PQserverVersion: "18.7 (Debian ..)" is 180007, "9.6.2" 90602.
fn version_num(version: &str) -> u32 {
    let numbers = version.split_whitespace().next().unwrap_or("").split('.');
    let mut n = numbers.map(|n| n.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok()).unwrap_or(0));
    let (major, minor, patch): (u32, u32, u32) = (n.next().unwrap_or(0), n.next().unwrap_or(0), n.next().unwrap_or(0));
    if major >= 10 {
        major * 10_000 + minor
    } else {
        (major * 100 + minor) * 100 + patch
    }
}

/// printSSLInfo (command.c:4515), on a terminal only.
fn print_ssl_info(st: &PsqlState) {
    if st.quiet || !st.interactive {
        return;
    }
    if let Some(i) = st.conn.as_ref().and_then(PgConn::ssl_info) {
        let alpn = if i.alpn.is_empty() { "none" } else { &i.alpn };
        println!(
            "SSL connection (protocol: {}, cipher: {}, compression: off, ALPN: {alpn})",
            i.protocol, i.cipher
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(s: &str) -> Options {
        parse_conninfo(s).unwrap()
    }

    const NONE: [(&str, Option<&str>); 3] = [("user", None), ("host", None), ("port", None)];

    #[test]
    fn a_version_is_one_number() {
        for (text, number) in [("18.7", 180_007), ("16.9 (Debian 16.9-1)", 160_009), ("19beta1", 190_000), ("9.6.2", 90_602), ("", 0)] {
            assert_eq!(version_num(text), number, "{text}");
        }
    }

    #[test]
    fn the_old_password_goes_only_to_the_same_user_host_and_port() {
        let old = options("host=h hostaddr=1.2.3.4 port=5432 user=u password=secret dbname=d sslmode=verify-full");
        let with = |dbname: Option<&str>, i: usize, v: &'static str| {
            let mut o = NONE;
            if !v.is_empty() {
                o[i].1 = Some(v);
            }
            connect_options(&old, dbname, o).unwrap()
        };
        let o = with(Some("other"), 0, "");
        assert_eq!((opt(&o, "dbname"), opt(&o, "password")), (Some("other"), Some("secret")));
        for (i, same) in [(0, "u"), (1, "h"), (2, "5432")] {
            let o = with(None, i, same);
            assert_eq!((opt(&o, "password"), opt(&o, "hostaddr")), (Some("secret"), Some("1.2.3.4")));
            let o = with(None, i, "x");
            assert_eq!(opt(&o, "password"), None);
            assert_eq!(opt(&o, "sslmode"), Some("verify-full"));
            assert_eq!(opt(&o, "hostaddr"), if i == 1 { None } else { Some("1.2.3.4") });
        }
        let o = with(Some("host=elsewhere"), 0, "");
        assert_eq!((opt(&o, "host"), opt(&o, "password")), (Some("elsewhere"), None));
        let o = with(Some("postgresql://u:new@elsewhere/"), 0, "");
        assert_eq!((opt(&o, "password"), opt(&o, "dbname")), (Some("new"), Some("d")));
        assert!(connect_options(&old, Some("nonsense=1"), NONE).is_err());
    }
}
