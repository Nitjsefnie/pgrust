//! One run of a recursive term goes on past `work` through the rows it appends to `next`, up to a bound.
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::setop::{IterDesc, RECURSIVE_SET};
use gravity_decompose::{Op, Source};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{Block, IntBinOp, IntCond, Type, Value};

use super::{bug, driver_word, set_word, word, Scan, WINDOW};
use crate::face::source::WinConds;
use crate::frame::env::Env;
use crate::frame::frame::Win;
use crate::frame::open::{Base, OpenWord, OpenWords};
use crate::frame::px::Px;
use crate::graph::Gx;

const T_UNSET: i64 = 0;
const T_WORK: i64 = 1;
const T_NEXT: i64 = 2;
/// Doubling from here, the rows made ahead of the reader stay under those it has.
const AHEAD_FIRST: i64 = 4;
const AHEAD_MAX: i64 = 512;

pub(super) struct RunOn {
    start: i32,
    read: i32,
    ahead: i32,
    table: i32,
}

/// PG's row order holds where the body alone runs again and takes its WorkTableScan row by row.
pub(super) fn takes(gx: &Gx<'_, '_>, q: usize, d: &IterDesc) -> bool {
    let body = d.body as usize;
    let p = &gx.pipelines()[body];
    let work = matches!(p.source, Source::Breaker { slot } if gx.life_of(body, slot) == gx.life_of(q, d.work));
    let by_row = |op: &Op<'_>| {
        matches!(
            op,
            Op::Filter(_)
                | Op::Project(_)
                | Op::Join(JoinDesc::Nest { .. } | JoinDesc::Probe { .. })
        )
    };
    let whole = d.read_whole && !d.term_volatile && !d.stream && d.seed.is_none();
    whole
        && work
        && p.ops.iter().all(by_row)
        && !crate::frame::instr::on()
        && gx
            .graph
            .reruns
            .iter()
            .any(|r| r.plan_id == RECURSIVE_SET && r.pipelines[..] == [d.body])
}

impl RunOn {
    pub(super) fn of(px: &mut Px<'_, '_>, q: usize, d: &IterDesc) -> Option<RunOn> {
        takes(px.gx, q, d).then(|| RunOn {
            start: driver_word(px, q, 7),
            read: driver_word(px, q, 8),
            ahead: driver_word(px, q, 9),
            table: driver_word(px, d.body as usize, 10),
        })
    }

    pub(super) fn open_words(&self, w: &mut OpenWords, driver: bool) {
        let mut open = |what, at, init| {
            w.declare(OpenWord::open(what, Base::Words, at, Type::I64, init));
        };
        if driver {
            open("setop.recursive rows read ahead", self.read, 0);
            open("setop.recursive bound ahead", self.ahead, AHEAD_FIRST);
        } else {
            open("setop.recursive table read", self.table, T_UNSET);
        }
    }
}

impl Scan<'_> {
    pub(super) fn on_window(
        &self,
        b: &mut FunctionBuilder<'_>,
        env: &mut Env,
        on: &RunOn,
        l_eof: Block,
    ) -> Win {
        let Some(view) = self.gen.view.as_ref().map(|v| v.words().0) else {
            bug(self.node, "a run-on body without its view")
        };
        let (l_open, l_on) = (b.create_block(&[]), b.create_block(&[]));
        let (l_again, l_turn, l_stop) = (
            b.create_block(&[]),
            b.create_block(&[]),
            b.create_block(&[]),
        );
        let (l_work, l_next) = (b.create_block(&[Type::I64]), b.create_block(&[Type::I64]));
        let l_win = b.create_block(&[Type::I64, Type::I64]);
        let [unset, of_work, of_next] = [T_UNSET, T_WORK, T_NEXT].map(|t| b.iconst(Type::I64, t));
        let table = env.load_word(b, on.table);
        let fresh = b.icmp(IntCond::Eq, table, unset);
        b.cond_br(fresh, (l_open, &[]), (l_on, &[]));
        b.switch_to(l_open);
        env.store_word(b, on.table, of_work);
        let h = word(b, env, self.gen.work.words().0);
        set_word(b, env, view, h);
        let start = env.load_word(b, on.start);
        b.br(l_work, &[start]);
        b.switch_to(l_on);
        let cursor = env.load_word(b, self.cursor);
        let past = b.icmp(IntCond::Eq, table, of_next);
        b.cond_br(past, (l_next, &[cursor]), (l_again, &[]));
        b.switch_to(l_again);
        b.br(l_work, &[cursor]);
        b.switch_to(l_work);
        let c = b.block_params(l_work)[0];
        let n = self.gen.work.count(b, env);
        let more = b.icmp(IntCond::Slt, c, n);
        b.cond_br(more, (l_win, &[c, n]), (l_turn, &[]));
        b.switch_to(l_turn);
        env.store_word(b, on.table, of_next);
        let h = word(b, env, self.gen.next.words().0);
        set_word(b, env, view, h);
        b.br(l_next, &[env.zero]);
        b.switch_to(l_next);
        let c = b.block_params(l_next)[0];
        let (n, ahead) = (self.gen.next.count(b, env), env.load_word(b, on.ahead));
        let more = b.icmp(IntCond::Slt, c, n);
        let room = b.icmp(IntCond::Slt, n, ahead);
        let go = b.int_bin(IntBinOp::And, more, room);
        b.cond_br(go, (l_win, &[c, n]), (l_stop, &[]));
        b.switch_to(l_stop);
        env.store_word(b, on.read, c);
        b.br(l_eof, &[env.zero]);
        b.switch_to(l_win);
        let (c, n) = (b.block_params(l_win)[0], b.block_params(l_win)[1]);
        self.window(b, c, n)
    }

    pub(super) fn run_on(&self, b: &mut FunctionBuilder<'_>, env: &mut Env, l_eof: Block) {
        let Some(on) = &self.on else { return };
        let (read, n) = (env.load_word(b, on.read), self.gen.work.count(b, env));
        let (more, l_go) = (b.icmp(IntCond::Slt, read, n), b.create_block(&[]));
        b.cond_br(more, (l_go, &[]), (l_eof, &[env.zero]));
        b.switch_to(l_go);
        env.store_word(b, on.start, read);
        env.store_word(b, on.read, env.zero);
        let ahead = env.load_word(b, on.ahead);
        let twice = b.int_bin(IntBinOp::Add, ahead, ahead);
        let cap = b.iconst(Type::I64, AHEAD_MAX);
        let past = b.icmp(IntCond::Sgt, twice, cap);
        let ahead = b.select(past, cap, twice);
        env.store_word(b, on.ahead, ahead);
    }

    pub(super) fn window(&self, b: &mut FunctionBuilder<'_>, c: Value, total: Value) -> Win {
        self.win.set(true);
        let w = b.iconst(Type::I64, WINDOW);
        let far = b.int_bin(IntBinOp::Add, c, w);
        let past = b.icmp(IntCond::Sgt, far, total);
        let end = b.select(past, total, far);
        Win {
            cursor: c,
            end,
            facts: WinConds::default(),
        }
    }
}
