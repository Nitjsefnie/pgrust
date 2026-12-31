//! A nest whose steps after it are lowered once.
use super::*;

/// D3776: the shared rest's block, made at the matched row (`on_row_shared`): its parameters are the inner's values, their
/// NULL flags, the final tag, the row's region mark and the carry.
struct Share<'g> {
    l_cont: Block,
    cells: PgVec<'g, Cell>,
    types: PgVec<'g, Type>,
    cols: PgVec<'g, Option<u16>>,
    seen: usize,
    mark: bool,
}

impl<'g> Loop<'g> {
    /// `on_row` for a sharing nest: the join qual in order, and a match enters the shared rest (`Share::l_cont`) with the
    /// inner row's values instead of lowering the rest here. The walk goes on past a dropped row only.
    fn on_row_shared<'e>(
        &self,
        b: &mut FunctionBuilder<'_>,
        env: &mut Env<'e, '_>,
        row: &RowVals,
        r: &RowVals,
        sh: &mut Option<Share<'g>>,
    ) -> (Carry<'e>, Option<Value>) {
        let mark = env.hir.mark(b);
        let seen = env.hir.seen();
        let plain = self.site_free(b, env, r);
        let r = plain.as_ref().unwrap_or(r);
        let types: PgVec<'g, Type> = r
            .vals
            .iter()
            .map(|&(v, _)| b.value_type(v))
            .collect_in(self.mcx);
        let (row2, map) = joined(row, (&r.row.cells, &r.vals, &r.cols), &r.carry, env.mcx);
        let ctypes: PgVec<'_, Type> = r
            .carry
            .params()
            .iter()
            .map(|&v| b.value_type(v))
            .collect_in(env.mcx);
        let jtypes: PgVec<'_, Type> = ctypes
            .iter()
            .copied()
            .chain([Type::Bool])
            .collect_in(env.mcx);
        let l_join = b.create_block(&jtypes[..]);
        let no = b.bconst(false);
        let saved = env.inner.replace(map);
        let mut l_drop = None;
        for &q in self.qual.iter() {
            let pass = self.ex.0.pred(b, env, self.node, &row2, q);
            let (l_yes, l_no) = (
                b.create_block(&[]),
                *l_drop.get_or_insert_with(|| b.create_block(&[])),
            );
            b.cond_br(pass, (l_yes, &[]), (l_no, &[]));
            b.switch_to(l_yes);
        }
        env.inner = saved;
        let l_on = b.current();
        if let Some(l) = l_drop {
            b.switch_to(l);
            crate::frame::instr::count_one(
                b,
                env.ctx,
                self.node,
                crate::frame::instr::Ctr::Filtered1,
            );
            if let Some(m) = mark {
                env.hir.give_back(b, m);
            }
            env.hir.reset_seen(b, seen, env.mcx);
            b.br(
                l_join,
                &mcx::concat_in(&[&r.carry.params()[..], &[no][..]], env.mcx),
            );
            b.switch_to(l_on);
        }
        let s = b.iconst(Type::I64, if self.single { SINGLE } else { MATCHED });
        env.store_word(b, self.offset, s);
        let args: PgVec<'_, Value> = r
            .vals
            .iter()
            .map(|v| v.0)
            .chain(r.vals.iter().map(|v| v.1.unwrap_or(no)))
            .chain([no])
            .chain(mark.into_iter().flat_map(|m| [m.0, m.1]))
            .chain(r.carry.params())
            .collect_in(env.mcx);
        if let Some(s) = sh {
            // a Memoize's replay after its fill (`Inner::one_form`)
            if s.types != types
                || s.cells != r.row.cells
                || s.cols != r.cols
                || s.mark != mark.is_some()
            {
                crate::refuse!(
                    self.node,
                    Reason::Bug {
                        payload: "a sharing nest's inner rows differ in form"
                    }
                );
            }
            b.br(s.l_cont, &args);
            env.memo.clear();
            return self.past_drop(b, env, l_join);
        }
        let mut ktypes: PgVec<'_, Type> = mcx::to_vec_in(&types[..], env.mcx);
        ktypes.extend_in(core::iter::repeat_n(Type::Bool, types.len() + 1));
        if mark.is_some() {
            ktypes.extend_in([Type::Ptr, Type::Ptr]);
        }
        ktypes.extend_from_slice_in(&ctypes[..]);
        let l_cont = b.create_block(&ktypes[..]);
        b.br(l_cont, &args);
        *sh = Some(Share {
            l_cont,
            cells: mcx::to_vec_in(&r.row.cells[..], self.mcx),
            types,
            cols: mcx::to_vec_in(&r.cols[..], self.mcx),
            seen,
            mark: mark.is_some(),
        });
        env.memo.clear();
        self.past_drop(b, env, l_join)
    }

    /// The walk past a row the join qual dropped: `l_join`'s carry and leave flag.
    fn past_drop<'e>(
        &self,
        b: &mut FunctionBuilder<'_>,
        env: &Env<'e, '_>,
        l_join: Block,
    ) -> (Carry<'e>, Option<Value>) {
        b.switch_to(l_join);
        let p = b.block_params(l_join);
        (
            Carry::from_params(&p[..p.len() - 1], env.mcx),
            Some(p[p.len() - 1]),
        )
    }

    /// `lower` for a sharing nest: `Share::l_cont` is entered by a matched row from the walk and by the NULL-extended row from
    /// `l_fin`; its end goes back to the walk past the inner row (a single match ends the outer row). `l_walk` takes a final
    /// flag, so it stays the one header of the loop for a final row re-entered after a stop too.
    #[inline(never)] // D3833: its frame stays out of `lower`'s, which every nest level of the walk's recursion holds
    pub(super) fn lower_shared<'e>(
        &self,
        b: &mut FunctionBuilder<'_>,
        env: &mut Env<'e, '_>,
        row: &RowVals,
        next: Next<'_, 'e>,
    ) -> Carry<'e> {
        if let Some(l) = self.lazy.as_ref() {
            l.wait(b, env, row, self.offset);
        }
        let t = b.bconst(true);
        let fresh = self.keep.then(|| {
            let o = env.load_word(b, self.offset);
            b.icmp(IntCond::Eq, o, env.zero)
        });
        for &(id, e) in self.params.iter() {
            let (v, valid) = self.ex.0.emit(b, env, self.node, row, e);
            let null = b.int_bin(IntBinOp::Xor, valid, t);
            crate::rerun::params::store_row(b, env, self.node, id, (v, null), fresh);
        }
        let x = env.x;
        let ctypes: PgVec<'_, Type> = row
            .carry
            .params()
            .iter()
            .map(|&v| b.value_type(v))
            .collect_in(env.mcx);
        let wtypes: PgVec<'_, Type> = [Type::I64, Type::Bool]
            .into_iter()
            .chain(ctypes.iter().copied())
            .collect_in(env.mcx);
        let (l_out, l_walk, l_fin) = (
            b.create_block(&ctypes[..]),
            b.create_block(&wtypes[..]),
            b.create_block(&ctypes[..]),
        );
        let o = env.load_word(b, self.offset);
        let later = later_set(b, env);
        let (zero, f) = (env.zero, b.bconst(false));
        let cp = row.carry.params();
        let mcx = env.mcx;
        let walk_args = |skip: Value, fin: Value, c: &[Value]| {
            [skip, fin]
                .into_iter()
                .chain(c.iter().copied())
                .collect_in(mcx)
        };
        let (l_fresh, l_res) = (b.create_block(&[]), b.create_block(&[]));
        let is_fresh = b.icmp(IntCond::Eq, o, zero);
        b.cond_br(is_fresh, (l_fresh, &[]), (l_res, &[]));
        b.switch_to(l_fresh);
        let r = self.inner.open(b, env);
        let bad = b.icmp(IntCond::Slt, r, zero);
        let l_go = b.create_block(&[]);
        b.cond_br(bad, (x.l_exit, &[r]), (l_go, &[]));
        b.switch_to(l_go);
        let w = b.iconst(Type::I64, WALKING);
        env.store_word(b, self.offset, w);
        b.br(l_walk, &walk_args(zero, f, &cp));
        b.switch_to(l_res);
        let outer_later: PgVec<'_, i32> = env
            .expands
            .iter()
            .filter(|e| env.step.is_some_and(|j| e.0 > j))
            .map(|e| e.1)
            .collect_in(env.mcx);
        let skip = match any_set(b, env, outer_later.into_iter().chain(self.inner.offsets())) {
            Some(l) => {
                let one = env.one;
                b.select(l, zero, one)
            }
            None => env.one,
        };
        let (l_r3, l_r4, l_r12, l_r4or12) = (
            b.create_block(&[]),
            b.create_block(&[]),
            b.create_block(&[]),
            b.create_block(&[]),
        );
        let (fv, sv) = (b.iconst(Type::I64, FINAL), b.iconst(Type::I64, SINGLE));
        let is_final = b.icmp(IntCond::Eq, o, fv);
        b.cond_br(is_final, (l_r3, &[]), (l_r4or12, &[]));
        b.switch_to(l_r4or12);
        let is_single = b.icmp(IntCond::Eq, o, sv);
        b.cond_br(is_single, (l_r4, &[]), (l_r12, &[]));
        b.switch_to(l_r3);
        match later {
            Some(l) => b.cond_br(l, (l_walk, &walk_args(zero, t, &cp)), (l_out, &cp)),
            None => b.br(l_out, &cp),
        }
        b.switch_to(l_r4);
        match later {
            Some(l) => b.cond_br(l, (l_walk, &walk_args(zero, f, &cp)), (l_out, &cp)),
            None => b.br(l_out, &cp),
        }
        b.switch_to(l_r12);
        b.br(l_walk, &walk_args(skip, f, &cp));
        b.switch_to(l_walk);
        b.mark_loop_header(l_walk);
        env.bounded.push_in(l_walk);
        let p = b.block_params(l_walk);
        let (skip, fin, wc) = (p[0], p[1], Carry::from_params(&p[2..], env.mcx));
        let l_go = b.create_block(&[]);
        b.cond_br(fin, (l_fin, &wc.params()), (l_go, &[]));
        b.switch_to(l_go);
        let mut sh = None;
        let c = self.inner.walk(b, env, &x, (wc, skip), &mut |b, env, r| {
            self.on_row_shared(b, env, row, r, &mut sh)
        });
        let st = env.load_word(b, self.offset);
        let w = b.iconst(Type::I64, WALKING);
        let unmatched = b.icmp(IntCond::Eq, st, w);
        match self.jt {
            Jt::Left => b.cond_br(unmatched, (l_fin, &c.params()), (l_out, &c.params())),
            _ => b.br(l_out, &c.params()),
        }
        let Some(sh) = sh else {
            shape(
                self.node,
                "a LEFT / ANTI nest whose inner hands on no row (its NULL-extended row's shape)",
            )
        };
        b.switch_to(l_fin);
        let fc = mcx::to_vec_in(&b.block_params(l_fin)[..], env.mcx);
        let s = b.iconst(Type::I64, FINAL);
        env.store_word(b, self.offset, s);
        // a lane cell's value is its element's address, which a reader loads before it tests NULL: a zeroed word's
        let lanes = sh.cells.iter().any(|c| matches!(c.at, At::Lane(_)));
        let blank = lanes.then(|| {
            let slot = b.declare_stack_slot(16, 8);
            let a = b.stack_addr(slot);
            b.store(a, 0, zero);
            b.store(a, 8, zero);
            a
        });
        let mut args: PgVec<'_, Value> =
            mcx::reserved_in(2 * sh.types.len() + 3 + fc.len(), env.mcx);
        for (c, &ty) in sh.cells.iter().zip(sh.types.iter()) {
            let v = match (c.at, blank) {
                (At::Lane(_), Some(a)) if ty == Type::Ptr => a,
                (At::Lane(_), Some(a)) => b.conv(ConvOp::PtrToInt, ty, a),
                _ => b.const_raw(ty, 0),
            };
            args.push_in(v);
        }
        args.extend_in(core::iter::repeat_n(t, sh.types.len() + 1));
        if sh.mark {
            let Some(m) = env.hir.mark(b) else {
                crate::refuse!(
                    self.node,
                    Reason::Bug {
                        payload: "a sharing nest's region mark lost"
                    }
                )
            };
            args.extend_in([m.0, m.1]);
        }
        args.extend_from_slice_in(&fc[..]);
        b.br(sh.l_cont, &args);
        b.switch_to(sh.l_cont);
        let ks = b.block_params(sh.l_cont);
        let n = sh.types.len();
        let tag = ks[2 * n];
        let m = sh.mark.then(|| (ks[2 * n + 1], ks[2 * n + 2]));
        let carry = Carry::from_params(&ks[2 * n + 1 + 2 * sh.mark as usize..], env.mcx);
        let cells: PgVec<'_, Cell> = sh
            .cells
            .iter()
            .map(|c| Cell {
                null: Nullable::Maybe,
                ..*c
            })
            .collect_in(env.mcx);
        let vals: PgVec<'_, (Value, Option<Value>)> =
            (0..n).map(|i| (ks[i], Some(ks[n + i]))).collect_in(env.mcx);
        // D3818: the inner row stays in reach of a write's or lock's EvalPlanQual redo (epq_ir.rs `Redo::Nest`), as
        // `on_row` / `final_row` keep it; whether it is the NULL-extended row is the block's tag, known at run time
        // (`Filled::At`); the outer row too, for a write whose target is an INNER or SEMI nest's inner (`on_row`). A MERGE,
        // whose NOT MATCHED row is a LEFT nest's NULL-extended one, does not share (`Gx::fills_share`)
        let filled = if self.jt == Jt::Left {
            Filled::At(tag)
        } else {
            Filled::No
        };
        env.redo_nests.push_in((
            self.node,
            (
                mcx::to_vec_in(&cells[..], env.mcx),
                mcx::to_vec_in(&vals[..], env.mcx),
                mcx::to_vec_in(&sh.cols[..], env.mcx),
                filled,
            ),
        ));
        let outer = self.jt != Jt::Left;
        if outer {
            env.redo_outers.push_in((
                self.node,
                (
                    mcx::to_vec_in(&row.row.cells[..], env.mcx),
                    mcx::to_vec_in(&row.vals[..], env.mcx),
                    mcx::to_vec_in(&row.cols[..], env.mcx),
                    Filled::No,
                ),
            ));
        }
        let (row2, map) = joined(row, (&cells, &vals, &sh.cols), &carry, env.mcx);
        let memo = env.memo.fork();
        let c = self.hand_on(b, env, (row2, map), next);
        env.memo.restore(memo);
        if outer {
            env.redo_outers.pop();
        }
        env.redo_nests.pop();
        let l_matched = b.create_block(&ctypes);
        b.cond_br(tag, (l_out, &c.params()), (l_matched, &c.params()));
        b.switch_to(l_matched);
        let cm = mcx::to_vec_in(&b.block_params(l_matched)[..], env.mcx);
        if let Some(m) = m {
            env.memo.clear();
            env.hir.give_back(b, m);
        }
        env.hir.reset_seen(b, sh.seen, env.mcx);
        match self.single {
            true => b.br(l_out, &cm),
            false => {
                // D3810: an inner expanding step that handed the row on (its offset set: a nest of a bushy plan) may have
                // more rows for the same inner row, so the walk re-enters it (`skip` 0) as a resumed call does
                let skip = match any_set(b, env, self.inner.offsets()) {
                    Some(l) => {
                        let one = env.one;
                        b.select(l, zero, one)
                    }
                    None => env.one,
                };
                b.br(l_walk, &walk_args(skip, f, &cm));
            }
        }
        b.switch_to(l_out);
        env.store_word(b, self.offset, zero);
        Carry::from_params(b.block_params(l_out), env.mcx)
    }
}
