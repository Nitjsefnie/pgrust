//! A frame's statement and its errors' context lines.
use super::*;

// C's plpgsql_exec_error_callback arg, shared with the context stack.
pub struct FrameShared {
    pub sig: std::rc::Rc<str>,
    pub stmt: core::cell::Cell<StmtAt>,
    pub text: core::cell::Cell<Option<&'static str>>,
    // err_var: wins over the statement's.
    pub var_lineno: core::cell::Cell<Option<i32>>,
}

#[derive(Clone, Copy)]
pub enum StmtAt {
    None,
    Block(i32),
    Stmt(*const PlStmt),
}

impl StmtAt {
    fn line_and_name(self) -> Option<(i32, &'static str)> {
        match self {
            StmtAt::None => None,
            StmtAt::Block(lineno) => Some((lineno, "statement block")),
            // SAFETY: a statement of the function the frame's estate
            // borrows; the frame goes with the estate.
            StmtAt::Stmt(s) => Some(unsafe { (stmt_lineno(&*s), stmt_typename(&*s)) }),
        }
    }
}

// A frame's line is attached at the first boundary the error crosses in it;
// frame exit clears plpgsql_context_attached for the outer frames.
#[cold]
pub(crate) fn attach_frame_context_at_catch(
    e: Box<types_error::PgError>,
    estate: &Estate<'_>,
) -> Box<types_error::PgError> {
    if e.plpgsql_context_attached {
        return e;
    }
    let mut e = attach_frame_line(e, estate);
    e.plpgsql_context_attached = true;
    e
}

#[cold]
pub(crate) fn attach_frame_context_at_exit(
    mut e: Box<types_error::PgError>,
    estate: &Estate<'_>,
) -> Box<types_error::PgError> {
    if e.plpgsql_context_attached {
        e.plpgsql_context_attached = false;
        return e;
    }
    attach_frame_line(e, estate)
}

fn frame_context_line(estate: &Estate<'_>) -> String {
    frame_context_line_of(&estate.frame)
}

// GetErrorContextStack minus this function's own frame.
pub(super) fn outer_context_at_catch(estate: &Estate<'_>) -> Option<String> {
    let stack = elog::GetErrorContextStack()?;
    let own = frame_context_line(estate);
    let rest = match stack.strip_prefix(own.as_str()) {
        Some(rest) => rest.strip_prefix('\n').unwrap_or(rest),
        None => stack.as_str(),
    };
    (!rest.is_empty()).then(|| rest.to_string())
}

pub(crate) fn frame_context_line_of(frame: &FrameShared) -> String {
    let sig = &frame.sig;
    let lineno = match frame.var_lineno.get() {
        Some(l) => Some(l),
        None => frame.stmt.get().line_and_name().map(|(l, _)| l),
    };
    if let Some(t) = frame.text.get() {
        match lineno {
            Some(lineno) if lineno > 0 => {
                format!("PL/pgSQL function {sig} line {lineno} {t}")
            }
            _ => format!("PL/pgSQL function {sig} {t}"),
        }
    } else if let Some((_, typename)) = frame.stmt.get().line_and_name() {
        match lineno {
            Some(lineno) if lineno > 0 => {
                format!("PL/pgSQL function {sig} line {lineno} at {typename}")
            }
            _ => format!("PL/pgSQL function {sig}"),
        }
    } else {
        format!("PL/pgSQL function {sig}")
    }
}

#[cold]
fn attach_frame_line(
    mut e: Box<types_error::PgError>,
    estate: &Estate<'_>,
) -> Box<types_error::PgError> {
    let line = frame_context_line(estate);
    e.add_context_line(line);
    e
}

pub(super) fn set_raise_fields(
    e: &mut PgError,
    column: Option<String>,
    constraint: Option<String>,
    datatype: Option<String>,
    table: Option<String>,
    schema: Option<String>,
) {
    e.column_name = column;
    e.constraint_name = constraint;
    e.datatype_name = datatype;
    e.table_name = table;
    e.schema_name = schema;
}
