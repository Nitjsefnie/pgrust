//! \if, \elif, \else and \endif (fe_utils/conditional.c, and command.c's
//! exec_command_if and the like). A branch that is not taken is scanned, but
//! neither run nor its variables read, and its text leaves the query again.

use crate::lexer::{LexState, OptionKind, Scanner};
use crate::{commands, log, PsqlState};

/// ifState.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Branch {
    True,
    False,
    /// The block's true branch is behind, or the block is in one not taken.
    Ignored,
    ElseTrue,
    ElseFalse,
}

/// IfStackElem: the branch, and the query as it was when that began.
pub struct Condition {
    branch: Branch,
    query_len: usize,
    lex_state: LexState,
}

impl PsqlState {
    /// conditional_active.
    pub fn branch_active(&self) -> bool {
        self.conditions.last().is_none_or(|c| matches!(c.branch, Branch::True | Branch::ElseTrue))
    }

    /// Whether the arguments of `cmd` are evaluated here: \\elif's are where no branch was taken yet, and nowhere else.
    pub fn evaluates(&self, cmd: &[u8]) -> bool {
        match self.conditions.last() {
            Some(c) if cmd == b"elif" => c.branch == Branch::False,
            _ => self.branch_active(),
        }
    }

    /// Runs `f` as in a branch that is not taken: no variable is read.
    pub fn ignoring<T>(&mut self, scan: &mut Scanner, f: impl FnOnce(&mut PsqlState, &mut Scanner) -> T) -> T {
        self.conditions.push(Condition { branch: Branch::Ignored, query_len: 0, lex_state: scan.lex_state() });
        let done = f(self, scan);
        self.conditions.pop();
        done
    }
}

/// is_true_boolean_expression, or ignore_boolean_expression in a branch not
/// taken: all arguments, read as one boolean.
fn expression(st: &PsqlState, scan: &mut Scanner, name: &str) -> bool {
    let mut words = Vec::new();
    while let Some(word) = commands::option(st, scan, OptionKind::Normal, false) {
        words.push(word);
    }
    st.branch_active() && commands::parse_bool(&words.join(&b' '), name) == Some(true)
}

/// An \\if or \\elif whose expression this port cannot read: the block is
/// there, and neither this branch nor a later one is taken.
pub fn undecided(st: &mut PsqlState, cmd: &[u8], scan: &Scanner) {
    if cmd == b"elif" {
        st.conditions.pop();
    }
    st.conditions.push(Condition { branch: Branch::Ignored, query_len: 0, lex_state: scan.lex_state() });
}

/// Runs `cmd` if it is one of the four, else None. Some(false) = it is out of
/// place, which is reported.
pub fn command(st: &mut PsqlState, cmd: &[u8], scan: &mut Scanner, query: &mut Vec<u8>) -> Option<bool> {
    use Branch::{ElseFalse, ElseTrue, False, Ignored, True};
    if cmd == b"if" {
        let branch = if st.branch_active() { True } else { Ignored };
        st.conditions.push(Condition { branch, query_len: query.len(), lex_state: scan.lex_state() });
        if !expression(st, scan, "\\if expression") && branch == True {
            st.conditions.last_mut().expect("just pushed").branch = False;
        }
        return Some(true);
    }
    if !matches!(cmd, b"elif" | b"else" | b"endif") {
        return None;
    }
    let name = String::from_utf8_lossy(cmd);
    let Some(top) = st.conditions.last_mut() else {
        log::error(format!("\\{name}: no matching \\if"));
        return Some(false);
    };
    let was = top.branch;
    if cmd != b"endif" && matches!(was, ElseTrue | ElseFalse) {
        log::error(format!("\\{name}: cannot occur after \\else"));
        return Some(false);
    }
    if matches!(was, True | ElseTrue) {
        // save_query_text_state: what the branch added stays.
        (top.query_len, top.lex_state) = (query.len(), scan.lex_state());
    } else {
        // discard_query_text.
        query.truncate(top.query_len);
        scan.set_lex_state(&top.lex_state);
    }
    match cmd {
        b"endif" => {
            st.conditions.pop();
        }
        b"else" => top.branch = if was == False { ElseTrue } else { ElseFalse },
        _ => {
            // The branch changes first: variables are read by it.
            top.branch = if was == False { True } else { Ignored };
            if !expression(st, scan, "\\elif expression") && was == False {
                st.conditions.last_mut().expect("in a block").branch = False;
            }
        }
    }
    Some(true)
}
