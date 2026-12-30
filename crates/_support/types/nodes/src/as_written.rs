/// What the plan of a statement as written, before the planner rewrote it, lets a cursor do (planner `written_scroll`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AsWritten {
    /// It scrolls by default.
    pub scrolls: bool,
    /// The range table index of the plain table whose scan makes its rows, one row each: what WHERE CURRENT OF names. 0
    /// for none.
    pub scan: u32,
}
