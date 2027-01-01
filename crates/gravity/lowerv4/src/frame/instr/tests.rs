use super::Bounds;

#[test]
fn a_node_counts_where_the_next_node_starts() {
    // a scan (6) with its qual (op 0) under a Hash (5) whose build is op 1: the scan's rows enter op 1, the Hash's reach
    // the end (a hash build counts its producer-top entry)
    let b = Bounds::of(&[(6, 0, false), (5, 1, false)], 2, true, &|_| false).unwrap();
    assert_eq!(
        b,
        Bounds {
            at: vec![vec![], vec![6]],
            end: vec![5],
            loops: vec![6, 5],
            out: false,
            win: false,
            src: Some(6),
            again: None
        }
    );
    // an aggregate's emit (2) into a Sort (1, producer-top, not a hash): the Sort's rows are its own emit's
    let b = Bounds::of(&[(2, 0, false), (1, 1, true)], 2, false, &|_| false).unwrap();
    assert_eq!(
        b,
        Bounds {
            at: vec![vec![], vec![2]],
            end: vec![],
            loops: vec![2],
            out: false,
            win: false,
            src: Some(2),
            again: None
        }
    );
    // a node of no op passes its rows on where the next one starts: both count at op 1
    let b = Bounds::of(
        &[(4, 0, false), (3, 1, false), (2, 1, false)],
        2,
        false,
        &|_| false,
    )
    .unwrap();
    assert_eq!(
        b,
        Bounds {
            at: vec![vec![], vec![4, 3]],
            end: vec![2],
            loops: vec![4, 3, 2],
            out: false,
            win: false,
            src: Some(4),
            again: None
        }
    );
    // a bitmap heap scan (6) after its index scan (7), both at op 0: the heap scan owns the source op, its quals' failures
    // are its own
    let b = Bounds::of(
        &[(7, 0, false), (6, 0, false), (5, 1, false)],
        2,
        false,
        &|_| false,
    )
    .unwrap();
    assert_eq!(b.src, Some(6));
}

/// `f(ctx)`: the base loaded at the entry, a loop whose body adds to a counter, an exit that writes one; `edge` passes
/// the base to the exit as an argument too.
fn counted_loop(edge: bool) -> (gravity_ir::Program, gravity_ir::Value) {
    use gravity_ir::{builder::ProgramBuilder, IntBinOp, IntCond, Type};
    let mut pb = ProgramBuilder::new();
    let f = pb.declare_func("f", &[Type::Ptr], &[Type::I64]);
    let base;
    {
        let mut b = pb.define(f);
        let ctx = b.params()[0];
        let block = b.load(Type::Ptr, ctx, super::hdr::PROGRAM as i32);
        base = b.load(Type::Ptr, block, super::prog::INSTR as i32);
        let (head, body) = (b.create_block(&[Type::I64]), b.create_block(&[]));
        let exit = if edge {
            b.create_block(&[Type::Ptr])
        } else {
            b.create_block(&[])
        };
        let (zero, one, ten) = (
            b.iconst(Type::I64, 0),
            b.iconst(Type::I64, 1),
            b.iconst(Type::I64, 10),
        );
        b.br(head, &[zero]);
        b.switch_to(head);
        let i = b.block_params(head)[0];
        let more = b.icmp(IntCond::Slt, i, ten);
        let (none, with): (&[gravity_ir::Value], [gravity_ir::Value; 1]) = (&[], [base]);
        let out: &[gravity_ir::Value] = if edge { &with } else { none };
        b.cond_br(more, (body, none), (exit, out));
        b.switch_to(body);
        let v = b.load(Type::I64, base, 8);
        let v = b.int_bin(IntBinOp::Add, v, one);
        b.store(base, 8, v);
        let next = b.int_bin(IntBinOp::Add, i, one);
        b.br(head, &[next]);
        b.switch_to(exit);
        let at = if edge { b.block_params(exit)[0] } else { base };
        b.store(at, 16, one);
        b.ret(&[zero]);
    }
    (pb.finish(), base)
}

#[test]
fn each_block_loads_the_counter_base_it_uses() {
    use gravity_ir::{Func, Op, Type};
    let rig = mcx::MemoryContext::new("test");
    let (mut ir, base) = counted_loop(false);
    assert!(super::local_bases(&mut ir.funcs[0], base, &[], rig.mcx()));
    gravity_ir::verify::verify(&ir).unwrap();
    let f = &ir.funcs[0];
    let ctx = f.blocks[f.entry.index()].params[0];
    let mut users = 0;
    for (bi, bb) in f
        .blocks
        .iter()
        .enumerate()
        .filter(|(bi, _)| *bi != f.entry.index())
    {
        let mut ops = Vec::new();
        bb.insts.iter().for_each(|i| i.op.operands_into(&mut ops));
        assert!(
            !ops.contains(&base),
            "block {bi} still reads the entry's base"
        );
        if let [a, c, ..] = &bb.insts[..] {
            if let (
                Op::Load {
                    ty: Type::Ptr,
                    ptr,
                    offset: 0,
                    ..
                },
                Op::Load {
                    ty: Type::Ptr,
                    ptr: p2,
                    offset,
                    ..
                },
            ) = (&a.op, &c.op)
            {
                assert!(
                    *ptr == ctx && Some(*p2) == a.result && *offset == super::prog::INSTR as i32
                );
                users += 1;
            }
        }
    }
    assert_eq!(users, 2);
    let (mut ir, base) = counted_loop(true);
    let before = ir.dup_func(Func(0));
    assert!(!super::local_bases(&mut ir.funcs[0], base, &[], rig.mcx()));
    assert_eq!(ir.funcs[0], before);
    // the loop's counter is a row's, left in memory: its block keeps the entry's base, the exit's write loads its own
    let (mut ir, base) = counted_loop(false);
    assert!(super::local_bases(&mut ir.funcs[0], base, &[8], rig.mcx()));
    let f = &ir.funcs[0];
    let reads = |bi: usize| {
        f.blocks[bi]
            .insts
            .iter()
            .any(|i| matches!(i.op, Op::Load { ptr, .. } | Op::Store { ptr, .. } if ptr == base))
    };
    assert_eq!((1..f.blocks.len()).filter(|&bi| reads(bi)).count(), 1);
}

#[test]
fn the_memo_key_is_the_content() {
    let ((a, va), (b, vb)) = (counted_loop(false), counted_loop(true));
    let bases = |v| vec![(gravity_ir::Func(0), v, vec![8])];
    let k = super::memo_key(&a, &bases(va));
    assert_eq!(k, super::memo_key(&counted_loop(false).0, &bases(va)));
    assert_ne!(k, super::memo_key(&b, &bases(vb)));
    assert_ne!(
        k,
        super::memo_key(&a, &[(gravity_ir::Func(0), va, vec![16])])
    );
    assert_ne!(k >> 64, k & u128::from(u64::MAX));
}

#[test]
fn no_bounds_out_of_order_and_a_write_counts_its_own() {
    assert_eq!(
        Bounds::of(&[(4, 1, false), (3, 0, false)], 2, false, &|_| false),
        None
    );
    assert_eq!(
        Bounds::of(&[(4, 0, false), (3, 3, false)], 2, false, &|_| false),
        None
    );
    let b = Bounds::of(&[(2, 0, false), (1, 1, false)], 2, false, &|n| n == 1).unwrap();
    assert_eq!(
        b,
        Bounds {
            at: vec![vec![], vec![2]],
            end: vec![],
            loops: vec![2],
            out: false,
            win: false,
            src: Some(2),
            again: None
        }
    );
}
