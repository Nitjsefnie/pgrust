use super::*;
use types_nodes::parsenodes::{GroupingSetKind, SortGroupClause};
use types_nodes::primnodes::Aggref;

const TBL: u32 = 16384;
const INT4: u32 = 23;
const INT8: u32 = 20;
const INT4EQ: u32 = 96;
const INT4LT: u32 = 97;
const COUNT_STAR: u32 = 2803;

fn cx() -> mcx::MemoryContext {
    crate::tests::install_fixtures();
    mcx::MemoryContext::new("groupingsets_union")
}

fn int4(mcx: Mcx<'_>, v: i32) -> Node<'_> {
    Node::mk_const(mcx, INT4, -1, 0, 4, datum::Datum::from_i32(v), false, true).unwrap()
}

fn sgc(mcx: Mcx<'_>, r: u32) -> Node<'_> {
    Node::mk(
        mcx,
        SortGroupClause {
            tleSortGroupRef: r,
            eqop: INT4EQ,
            sortop: INT4LT,
            reverse_sort: false,
            nulls_first: false,
            hashable: true,
        },
    )
    .unwrap()
}

fn group_var<'m>(mcx: Mcx<'m>, attno: i16, nullable: bool) -> Node<'m> {
    let varnullingrels = if nullable {
        types_nodes::Bitmapset::make_singleton(mcx, 2).unwrap()
    } else {
        types_nodes::Bitmapset::empty()
    };
    Node::mk(
        mcx,
        Var {
            varno: 2,
            varattno: attno,
            vartype: INT4,
            vartypmod: -1,
            varcollid: 0,
            varnullingrels,
            varlevelsup: 0,
            varnosyn: 2,
            varattnosyn: attno,
            location: -1,
            ..Default::default()
        },
    )
    .unwrap()
}

fn te<'m>(mcx: Mcx<'m>, expr: Node<'m>, resno: i16, name: &'m str, r: u32) -> Node<'m> {
    Node::mk(
        mcx,
        TargetEntry {
            expr,
            resno,
            resname: Some(name),
            ressortgroupref: r,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        },
    )
    .unwrap()
}

fn simple<'m>(mcx: Mcx<'m>, r: i32) -> Node<'m> {
    Node::mk_grouping_set(
        mcx,
        GroupingSetKind::GROUPING_SET_SIMPLE,
        NodeList::make1(mcx, Node::mk_integer(mcx, r).unwrap()).unwrap(),
        -1,
    )
    .unwrap()
}

fn rollup(mcx: Mcx<'_>) -> Query<'_> {
    let rel = Node::mk(
        mcx,
        RangeTblEntry {
            rtekind: RTEKind::RTE_RELATION,
            relid: TBL,
            relkind: b'r',
            rellockmode: 1,
            inFromCl: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut groupexprs = NodeList::nil();
    groupexprs
        .lappend(mcx, Node::mk_var(mcx, 1, 1, INT4, -1, 0, 0).unwrap())
        .unwrap();
    groupexprs
        .lappend(mcx, Node::mk_var(mcx, 1, 2, INT4, -1, 0, 0).unwrap())
        .unwrap();
    let mut colnames = NodeList::nil();
    colnames
        .lappend(mcx, Node::mk_string(mcx, "a").unwrap())
        .unwrap();
    colnames
        .lappend(mcx, Node::mk_string(mcx, "b").unwrap())
        .unwrap();
    let eref = mcx::alloc_leak_in(
        mcx,
        Alias {
            aliasname: Some("*GROUP*"),
            colnames,
        },
    )
    .unwrap();
    let group = Node::mk(
        mcx,
        RangeTblEntry {
            rtekind: RTEKind::RTE_GROUP,
            groupexprs,
            eref: Some(eref),
            ..Default::default()
        },
    )
    .unwrap();
    let mut refs = IntList::nil();
    refs.lappend(mcx, 1).unwrap();
    refs.lappend(mcx, 2).unwrap();
    let grouping = Node::mk(
        mcx,
        GroupingFunc {
            args: NodeList::make2(mcx, group_var(mcx, 1, false), group_var(mcx, 2, true)).unwrap(),
            refs,
            cols: IntList::nil(),
            agglevelsup: 0,
            location: -1,
        },
    )
    .unwrap();
    let count = Node::mk(
        mcx,
        Aggref {
            aggfnoid: COUNT_STAR,
            aggtype: INT8,
            aggstar: true,
            ..Aggref::default()
        },
    )
    .unwrap();
    let mut tlist = NodeList::nil();
    tlist
        .lappend(mcx, te(mcx, group_var(mcx, 1, false), 1, "a", 1))
        .unwrap();
    tlist
        .lappend(mcx, te(mcx, group_var(mcx, 2, true), 2, "b", 2))
        .unwrap();
    tlist
        .lappend(mcx, te(mcx, grouping, 3, "grouping", 0))
        .unwrap();
    tlist.lappend(mcx, te(mcx, count, 4, "count", 0)).unwrap();
    let rollup = Node::mk_grouping_set(
        mcx,
        GroupingSetKind::GROUPING_SET_ROLLUP,
        NodeList::make2(mcx, simple(mcx, 1), simple(mcx, 2)).unwrap(),
        -1,
    )
    .unwrap();
    Query {
        commandType: CmdType::CMD_SELECT,
        canSetTag: true,
        hasAggs: true,
        hasGroupRTE: true,
        rtable: NodeList::make2(mcx, rel, group).unwrap(),
        jointree: Some(
            mcx::alloc_leak_in(
                mcx,
                FromExpr {
                    fromlist: NodeList::make1(mcx, Node::mk_range_tbl_ref(mcx, 1).unwrap())
                        .unwrap(),
                    quals: None,
                },
            )
            .unwrap(),
        ),
        targetList: tlist,
        groupClause: NodeList::make2(mcx, sgc(mcx, 1), sgc(mcx, 2)).unwrap(),
        groupingSets: NodeList::make1(mcx, rollup).unwrap(),
        sortClause: NodeList::make1(mcx, sgc(mcx, 1)).unwrap(),
        ..Query::default()
    }
}

fn arm_by_keys<'m>(union: &Query<'m>, keys: usize) -> &'m Query<'m> {
    union
        .rtable
        .iter()
        .map(|n| n.as_range_tbl_entry().unwrap().subquery.unwrap())
        .find(|a| a.groupClause.len() == keys)
        .unwrap_or_else(|| panic!("no arm with {keys} keys"))
}

fn const_of(n: Node<'_>) -> (bool, i32) {
    let c = n.as_const().expect("a Const");
    (c.constisnull, c.constvalue.as_i32())
}

#[test]
fn rollup_is_three_arms_under_the_level() {
    let ctx = cx();
    let mcx = ctx.mcx();
    let q = rollup(mcx);
    let outer = alternative(mcx, &q).unwrap().expect("rewritten");
    assert_eq!(outer.rtable.len(), 1);
    assert!(
        outer.groupingSets.is_nil()
            && outer.groupClause.is_nil()
            && !outer.hasAggs
            && !outer.hasGroupRTE
    );
    assert_eq!(
        outer.sortClause.len(),
        1,
        "the level's ORDER BY stays above the union"
    );
    assert_eq!(outer.targetList.len(), 4);
    for (k, n) in outer.targetList.iter().enumerate() {
        let te = n.as_target_entry().unwrap();
        let v = te.expr.as_var().expect("a column of the union");
        assert_eq!((v.varno, v.varattno as usize), (1, k + 1));
    }
    let union = outer
        .rtable
        .nth(0)
        .as_range_tbl_entry()
        .unwrap()
        .subquery
        .unwrap();
    assert!(union.setOperations.is_some());
    assert_eq!(union.rtable.len(), 3);
    assert_eq!(union.targetList.len(), 4);

    let both = arm_by_keys(union, 2);
    assert!(both.groupingSets.is_nil());
    assert_eq!(
        const_of(both.targetList.nth(2).as_target_entry().unwrap().expr),
        (false, 0)
    );
    let b = both.targetList.nth(1).as_target_entry().unwrap();
    assert_eq!(b.ressortgroupref, 2);
    let bv = b.expr.as_var().unwrap();
    assert!(
        bv.varnullingrels.is_empty() && bv.varno == 2 && bv.varattno == 2,
        "in the set: the GROUP Var, no longer nullable"
    );

    let a_only = arm_by_keys(union, 1);
    assert_eq!(
        const_of(a_only.targetList.nth(2).as_target_entry().unwrap().expr),
        (false, 1)
    );
    let b = a_only.targetList.nth(1).as_target_entry().unwrap();
    assert_eq!(b.ressortgroupref, 0);
    assert_eq!(const_of(b.expr), (true, 0), "outside the set: NULL");
    let group = a_only.rtable.nth(1).as_range_tbl_entry().unwrap();
    assert_eq!(
        group.groupexprs.len(),
        1,
        "the arm's GROUP RTE is parallel to its GROUP BY"
    );

    let none = arm_by_keys(union, 0);
    assert!(
        none.groupingSets.is_nil() && none.groupClause.is_nil(),
        "the empty set over aggregates is the plain aggregate"
    );
    assert_eq!(
        const_of(none.targetList.nth(2).as_target_entry().unwrap().expr),
        (false, 3)
    );
    assert_eq!(
        const_of(none.targetList.nth(0).as_target_entry().unwrap().expr),
        (true, 0)
    );
    assert!(none
        .targetList
        .nth(3)
        .as_target_entry()
        .unwrap()
        .expr
        .as_aggref()
        .is_some());
}

#[test]
fn the_empty_set_without_aggregates_stays_group_by_unit() {
    let ctx = cx();
    let mcx = ctx.mcx();
    let mut q = rollup(mcx);
    q.targetList = NodeList::make2(mcx, q.targetList.nth(0), q.targetList.nth(1)).unwrap();
    q.hasAggs = false;
    let outer = alternative(mcx, &q).unwrap().expect("rewritten");
    let union = outer
        .rtable
        .nth(0)
        .as_range_tbl_entry()
        .unwrap()
        .subquery
        .unwrap();
    let none = arm_by_keys(union, 0);
    assert_eq!(
        none.groupingSets.len(),
        1,
        "GROUP BY (): one group over an empty input too"
    );
    assert!(none
        .groupingSets
        .nth(0)
        .as_grouping_set()
        .is_some_and(|g| g.kind == GroupingSetKind::GROUPING_SET_EMPTY));
}

#[test]
fn a_set_returning_grouping_expression_is_not_rewritten() {
    let ctx = cx();
    let mcx = ctx.mcx();
    let q = rollup(mcx);
    let srf = Node::mk(
        mcx,
        types_nodes::primnodes::FuncExpr {
            funcid: 1067,
            funcresulttype: INT4,
            funcretset: true,
            funcvariadic: false,
            funcformat: types_nodes::primnodes::CoercionForm::COERCE_EXPLICIT_CALL,
            funccollid: 0,
            inputcollid: 0,
            args: NodeList::make2(mcx, int4(mcx, 1), int4(mcx, 2)).unwrap(),
            location: -1,
        },
    )
    .unwrap();
    let group = q.rtable.nth(1);
    let mut groupexprs = NodeList::nil();
    groupexprs.lappend(mcx, srf).unwrap();
    groupexprs
        .lappend(mcx, Node::mk_var(mcx, 1, 2, INT4, -1, 0, 0).unwrap())
        .unwrap();
    // SAFETY: the test's own tree.
    unsafe { group.with_mut::<RangeTblEntry, _>(|r| r.groupexprs = groupexprs) }.unwrap();
    assert!(alternative(mcx, &q).unwrap().is_none());
}

#[test]
fn outer_and_cte_references_count_the_levels_put_above_an_arm() {
    let ctx = cx();
    let mcx = ctx.mcx();
    for (sets, levels) in [(simple(mcx, 1), 1), (rollup(mcx).groupingSets.nth(0), 2)] {
        let mut q = rollup(mcx);
        q.groupingSets = NodeList::make1(mcx, sets).unwrap();
        q.havingQual = Some(Node::mk_var(mcx, 1, 1, INT4, -1, 0, 1).unwrap());
        let cte = RangeTblEntry {
            rtekind: RTEKind::RTE_CTE,
            ctename: Some("c"),
            inFromCl: true,
            ..Default::default()
        };
        q.rtable.lappend(mcx, Node::mk(mcx, cte).unwrap()).unwrap();
        let outer = alternative(mcx, &q).unwrap().expect("rewritten");
        let inner = outer
            .rtable
            .nth(0)
            .as_range_tbl_entry()
            .unwrap()
            .subquery
            .unwrap();
        let arm = if levels == 1 {
            inner
        } else {
            arm_by_keys(inner, 2)
        };
        assert_eq!(
            arm.havingQual.unwrap().as_var().unwrap().varlevelsup,
            1 + levels
        );
        assert_eq!(
            arm.rtable.nth(2).as_range_tbl_entry().unwrap().ctelevelsup,
            levels
        );
    }
}

#[test]
fn a_level_without_sets_is_untouched() {
    let ctx = cx();
    let mcx = ctx.mcx();
    let mut q = rollup(mcx);
    q.groupingSets = NodeList::nil();
    assert!(alternative(mcx, &q).unwrap().is_none());
}
