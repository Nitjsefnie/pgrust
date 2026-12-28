//! The Material's pulled child: a union's arms, or a recheck's stored row.
use super::*;

/// The reader `ik` of fill `kf` over a settled union: an arm is opened when a reader first reaches it, a pruned one never.
pub(super) fn union_reader<'g>(
    px: &mut Px<'g, '_>,
    (ik, kf): (usize, usize),
    cols: &NodeList<'_>,
    w_j: i32,
    node: i32,
) -> PgBox<'g, dyn SourceMech + 'g> {
    let gx = px.gx;
    let feeds =
        crate::rerun::spool::form::union_pull(gx, kf).unwrap_or_else(|why| shape(node, why));
    let fp = &gx.pipelines()[kf];
    let skips = crate::rerun::union_arms::pull_skips(px, kf, &feeds, node);
    // D3612: a run-time pruning over InitPlans that may raise or act, decided at the first pull
    let late = match fp.ops.first() {
        Some(Op::Append(AppendDesc::Union { prune: Some(d), .. }))
            if crate::rerun::spool::form::pull_late(gx, kf) =>
        {
            Some(d)
        }
        _ => None,
    };
    let src = crate::rerun::inner_arms::pulled(px, ik, &feeds, skips, late, node);
    let body = &fp.ops[..fp.ops.len() - 1];
    let ident = px.ident(ik);
    let steps = px.making(kf, ident, |px| child_steps(px, kf, body.len(), None));
    let mut words = OpenWords::new_in(px.mcx());
    src.open_words(&mut words);
    steps.iter().for_each(|s| s.open_words(&mut words));
    if words.words.iter().any(|w| w.base == Base::State)
        || steps.iter().any(|s| s.expand().is_some())
    {
        shape(node, LOUD_CHILD);
    }
    let pos = px.frame_word(WordKey::Open {
        face: Face::Nest,
        k: ik,
        j: u64::MAX,
        i: 3,
    }) as i32
        * 8;
    let (rec, st) = Rec::declare(px, ik, kf, node, cols, 2);
    mcx::pg_box_dyn!(px.mcx(), Reader { child: None, arms: Some(Pulled { src, steps, words, pos }), rec, st, w_j, node, held: None, fresh: None, cap: None, copy: None } => dyn SourceMech + 'g)
}

impl Reader<'_> {
    /// Under a recheck's stored COPY row, child `c` is that one row, its quals and projection run again.
    pub(super) fn stored_row(
        &self,
        b: &mut FunctionBuilder<'_>,
        env: &mut Env,
        c: &Child<'_>,
        (l_eof, l_ready): (Block, Block),
    ) {
        use crate::rerun::epq::copy_row;
        let Some((e, first)) = &self.copy else { return };
        let (l_copy, l_row, l_own) = (
            b.create_block(&[]),
            b.create_block(&[]),
            b.create_block(&[]),
        );
        let on = copy_row::copying(b, env, e.site.get());
        b.cond_br(on, (l_copy, &[]), (l_own, &[]));
        b.switch_to(l_copy);
        b.store(env.params, self.st as i32 * 8, env.one);
        let none = copy_row::none(b, env, e.site.get());
        b.cond_br(none, (l_eof, &[env.zero]), (l_row, &[]));
        b.switch_to(l_row);
        let memo = env.memo.set_aside();
        env.memo.clear();
        let row = copy_row::row(b, env, e, PgVec::new_in(env.mcx));
        let out = crate::rerun::spool::child::chain(
            b,
            env,
            &c.steps[*first..],
            &row,
            &mut |b, env, r| {
                self.rec.append(b, env, r);
                Carry::new(env.one, env.mcx)
            },
        );
        let passed = b.icmp(IntCond::Ne, out.out, env.zero);
        b.cond_br(passed, (l_ready, &[]), (l_eof, &[env.zero]));
        env.memo.restore(memo);
        b.switch_to(l_own);
    }
}
