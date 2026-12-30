//! Pairs of a grouped count of distinct values that hold their group's number, from a table the workers share (kernels
//! table/names.rs), in place of its key words and representatives. The table is small and never spills: a run that meets
//! more groups ends, and the statement runs without it (`effects::unscaling`), so no row may have left before.
//! shortcut: a key kept as a copied text (a heap table's) has no number, its copies move; name them once they stay.
use gravity_abi::breaker::{KeyKind, RecordLayout, ACC_SLOT_BASE};
use gravity_decompose::effects::{licence, unscaling, Departure, Effects, Licence};
use gravity_expr::emit::hash::{emit_image_eq_at, emit_key_hash_of, ImageValues};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{HostFlags, IntBinOp, Type, Value};
use gravity_kernels::table::names::{group_number, names_stride, NAMES_BITS, NAMES_HDR, NAMES_MAX};
use gravity_program::protos::{Proto, ProtoKind};
use gravity_program::GroupNames;

use crate::frame::env::Env;
use crate::frame::px::{Late, Px};
use crate::frame::row::RowVals;
use crate::ops::agg::hashagg::GroupRec;
use crate::ops::group::pairs_multi::{Tagged, LIVE};

pub(crate) struct Names {
    pub desc: GroupNames,
    pub pair: RecordLayout,
    pub live: u64,
    licence: Licence,
}

/// Words saved that pay for a row's lookup; a pair without riders pays once it is half as long.
const LEAST: usize = 4;

fn pays(rows: u64, a: &[u64; 4]) -> u64 {
    (a[0] <= NAMES_MAX / 4 && rows / 64 >= a[0]) as u64
}

pub(crate) fn of(
    px: &mut Px<'_, '_>,
    k: usize,
    rec: &GroupRec<'_, '_>,
    t: &Tagged,
) -> Option<Names> {
    let (g, l) = (rec.g, &rec.layout);
    let plain =
        !rec.hosted && rec.dep.is_none() && rec.bare == 0 && l.partition_keys() == l.nkeys();
    let armed = px
        .gx
        .graph
        .stmt
        .is_none_or(|s| gravity_decompose::effects::in_append(s, g.node_id));
    let coded = rec.reps[..t.gk]
        .iter()
        .flatten()
        .all(|r| !r.datum && !r.nocode);
    // the reader knows one table: an arm, or a join's unmatched rows, that fills the same group would number in its own
    let ps = px.gx.pipelines();
    let slot = ps[k].desc.produces();
    let shared = (0..ps.len()).any(|p| p != k && ps[p].desc.produces() == slot);
    if unscaling() || !plain || !coded || armed || shared {
        return None;
    }
    let implicit = l.flags & gravity_abi::breaker::LAYOUT_IMPLICIT_COUNT != 0;
    let slots = l.nslots() - implicit as usize;
    // after the riders, a group key's before an argument's
    let reps = || {
        rec.reps[..t.gk]
            .iter()
            .zip(g.keys.iter())
            .filter(|(r, _)| r.is_some())
            .map(|(_, k)| k.rep as usize)
    };
    let riders = g
        .keys
        .iter()
        .map(|k| k.rep as usize)
        .fold(slots, usize::min);
    let n = 1 + if t.packed { 0 } else { t.w };
    let bare = riders == 0 && n <= gravity_abi::breaker::MAX_RECORD_KEYS;
    let saved = t.gw + t.flags as usize + slots - riders;
    if reps().enumerate().any(|(i, s)| s != riders + i)
        || saved < if bare { n.min(LEAST) } else { LEAST }
    {
        return None;
    }
    let rows = px.gx.pipelines()[k].desc.predicted_rows;
    if gravity_lower::inputs::key::decide(k, false, rows, pays, [g.groups, 0, 0, 0]) == 0 {
        return None;
    }
    let raises = Effects {
        acts: px.gx.graph.acts,
        ..Effects::RAISES
    };
    let licence = licence(raises, Departure::Ahead)
        .ok()
        .filter(|_| px.licensed_late(k, true) == Late::No)?;
    let kinds = [KeyKind::I64; 256];
    let pair = if bare {
        RecordLayout::keyed(&kinds[..n], 0)
    } else {
        // a pair of a further tag counts no row
        let count = (0..riders).find(|&j| t.tags == 1 && l.slot_off(j) == l.sentinel_off());
        gravity_program::record_layout_at(
            px.arena,
            &kinds[..n],
            &l.slot_kinds()[..riders],
            l.has_validity(),
            count,
        )
    };
    let stride = names_stride(t.gw + t.flags as usize + reps().count());
    let desc = GroupNames {
        word: px.proto_words(1),
        stride: stride as u16,
        first: u8::try_from(ACC_SLOT_BASE as usize + riders).ok()?,
    };
    px.declare_proto(
        Proto::new(ProtoKind::GroupNames, k as u16)
            .words(desc.word, 1)
            .arg(stride as u64),
    );
    fires::fire("agg.distinct_numbered");
    Some(Names {
        desc,
        pair,
        live: if bare { LIVE } else { 0 },
        licence,
    })
}

impl Names {
    pub(crate) fn hold(&self, px: &mut Px<'_, '_>, k: usize) {
        px.licensed(k, &self.licence);
    }

    pub(crate) fn number(
        &self,
        b: &mut FunctionBuilder<'_>,
        env: &mut Env,
        rec: &GroupRec<'_, '_>,
        row: &RowVals,
        words: &[Value],
    ) -> Value {
        let stride = self.desc.stride as usize;
        let h = emit_key_hash_of(b, words);
        let table = b.load(Type::Ptr, env.params, 8 * self.desc.word as i32);
        let shift = b.iconst(Type::I64, 64 - NAMES_BITS as i64);
        let home = b.int_bin(IntBinOp::Ushr, h, shift);
        let size = b.iconst(Type::I64, 8 * stride as i64);
        let off = b.int_bin(IntBinOp::Mul, home, size);
        let at = b.ptr_add(table, off, 1, 8 * NAMES_HDR as i32);
        let mut entry = vec![b.int_bin(IntBinOp::Or, h, env.one)]; // alloc: Program
        entry.extend_from_slice(words); // alloc: Program
        let entry = ImageValues { words: entry };
        let (l_miss, l_out) = (b.create_block(&[]), b.create_block(&[Type::I64]));
        let hit = emit_image_eq_at(b, &entry, at, 0);
        b.cond_br(hit, (l_out, &[home]), (l_miss, &[]));
        b.switch_to(l_miss);
        env.aside(|env| {
            let reps = crate::table::emit_group::rep_words(rec, b, env, row);
            let slot = b.declare_stack_slot(8 * stride as u32, 8);
            let sp = b.stack_addr(slot);
            for (i, w) in entry
                .words
                .iter()
                .copied()
                .chain(reps.iter().copied().flatten())
                .take(stride)
                .enumerate()
            {
                b.store(sp, 8 * i as i32, w);
            }
            let flags = HostFlags {
                touches_memory: true,
                may_error: true,
                ..HostFlags::default()
            };
            let host = b.declare_host_once(
                "group_number",
                &[Type::Ptr, Type::Ptr, Type::Ptr, Type::I64, Type::I64],
                Some(Type::I64),
                gravity_abi::host_words!(group_number(ctx, table, at, keys, stride)),
                flags,
            );
            let (keys, stride) = (
                b.iconst(Type::I64, words.len() as i64),
                b.iconst(Type::I64, stride as i64),
            );
            let n = b
                .call_host(host, &[env.ctx, table, sp, keys, stride], Some(Type::I64))
                .expect("group_number returns a number or a status");
            crate::table::bypass::fail_on(b, env, &env.x, n);
            b.br(l_out, &[n]);
        });
        b.switch_to(l_out);
        b.block_params(l_out)[0]
    }
}
