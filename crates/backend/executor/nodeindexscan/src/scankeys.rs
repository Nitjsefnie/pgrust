//! ExecIndexBuildScanKeys (nodeIndexscan.c).

use super::*;

/// `ExecIndexBuildScanKeys`, cases 1 (indexkey op Const), 2 (runtime key), 3 (RowCompare, Const or
/// runtime members), 4 (ScalarArrayOp.
#[allow(clippy::too_many_arguments)]
pub fn exec_index_build_scan_keys<'mcx>(
    mcx: Mcx<'mcx>,
    index: &Relation<'mcx>,
    quals: &NodeList<'mcx>,
    params: ParamBind<'mcx>,
    isorderby: bool,
    runtime_keys: &mut PgVec<'mcx, IndexRuntimeKeyInfo<'mcx>>,
    mut array_keys: Option<&mut PgVec<'mcx, IndexArrayKeyInfo<'mcx>>>,
    sub: Option<::execexpr::SubplanCompileEnv>,
) -> PgResult<PgVec<'mcx, ScanKeyData>> {
    let indnkeyatts = index.indnkeyatts();
    let mut scan_keys: PgVec<'mcx, ScanKeyData> = PgVec::new_in(mcx);
    scan_keys
        .try_reserve_exact(quals.len())
        .map_err(|_| Box::new(mcx.oom(quals.len() * core::mem::size_of::<ScanKeyData>())))?;
    // Row headers point into this flat buffer: size it exactly up front so
    // the member pointers stay stable.
    let n_row_members: usize = quals
        .iter()
        .filter(|q| q.node_tag() == NodeTag::T_RowCompareExpr)
        .map(|q| q.as_row_compare_expr().unwrap().opnos.len())
        .sum();
    let mut row_subkeys: PgVec<'mcx, ScanKeyData> = PgVec::new_in(mcx);
    row_subkeys
        .try_reserve_exact(n_row_members)
        .map_err(|_| Box::new(mcx.oom(n_row_members * core::mem::size_of::<ScanKeyData>())))?;

    for clause in quals.iter() {
        let op = match clause.node_tag() {
            NodeTag::T_OpExpr => clause.as_op_expr().unwrap(),
            NodeTag::T_RowCompareExpr => {
                // (indexkey, indexkey, ...) op (expression, expression, ...): one SK_ROW_HEADER key
                // whose sk_argument points at its SK_ROW_MEMBER run in the state-owned flat subkey
                // buffer (ExecIndexBuildScanKeys).
                let rc = clause.as_row_compare_expr().unwrap();
                let n_members = rc.opnos.len();
                let first_member = row_subkeys.len();
                for i in 0..n_members {
                    let mut leftop = rc.largs.nth(i);
                    if leftop.node_tag() == NodeTag::T_RelabelType {
                        leftop = leftop.as_relabel_type().unwrap().arg;
                    }
                    let var = leftop
                        .as_var()
                        .filter(|v| v.varno == INDEX_VAR)
                        .unwrap_or_else(|| {
                            types_error::elog_error!("indexqual doesn't have key on left side")
                        });
                    let varattno = var.varattno;
                    if varattno < 1 || varattno as i32 > indnkeyatts {
                        types_error::elog_error!("bogus RowCompare index qualification");
                    }
                    let opfamily = index.rd_opfamily[varattno as usize - 1];
                    let (op_strategy, op_lefttype, op_righttype) =
                        lsyscache::get_op_opfamily_properties(rc.opnos.nth(i), opfamily, false)?;
                    if op_strategy != rc.cmptype {
                        types_error::elog_error!(
                            "RowCompare index qualification contains wrong operator"
                        );
                    }
                    // BTORDER_PROC: subkeys carry the 3-way comparison proc.
                    let opfuncid =
                        lsyscache::get_opfamily_proc(opfamily, op_lefttype, op_righttype, 1)?;
                    types_error::elog_assert!(
                        opfuncid != 0,
                        "missing support function 1({op_lefttype},{op_righttype}) in opfamily {opfamily}"
                    );

                    let mut rightop = rc.rargs.nth(i);
                    if rightop.node_tag() == NodeTag::T_RelabelType {
                        rightop = rightop.as_relabel_type().unwrap().arg;
                    }
                    let (flags, scanvalue) = match rightop.as_const() {
                        Some(con) => (
                            SK_ROW_MEMBER | if con.constisnull { SK_ISNULL } else { 0 },
                            con.constvalue,
                        ),
                        // A non-Const member becomes a runtime key targeting the subkey about to be
                        // pushed (C stores the subkey pointer).
                        None => {
                            let this_sub_key = unsafe {
                                NonNull::new_unchecked(
                                    row_subkeys.as_mut_ptr().add(row_subkeys.len()),
                                )
                            };
                            runtime_keys.push(IndexRuntimeKeyInfo {
                                scan_key: 0,
                                orderby: false,
                                row_member: Some(this_sub_key),
                                key_expr: ::execexpr::exec_init_expr_subplans(
                                    mcx,
                                    Some(rightop),
                                    params,
                                    sub,
                                )?
                                .expect("runtime key expr compiles"),
                                key_toastable: lsyscache::get_typlen(op_righttype)? == -1,
                            });
                            (SK_ROW_MEMBER, ::datum::Datum::from_usize(0))
                        }
                    };

                    let mut sub = ScanKeyData::empty();
                    sub.sk_flags = flags;
                    sub.sk_attno = varattno;
                    sub.sk_strategy = op_strategy as StrategyNumber;
                    sub.sk_subtype = op_righttype;
                    sub.sk_collation = rc.inputcollids.nth(i);
                    fmgr_core::fmgr_info_into(opfuncid, &mut sub.sk_func)?;
                    sub.sk_argument = scanvalue;
                    row_subkeys.push(sub);
                }
                row_subkeys.last_mut().expect("nonempty row").sk_flags |= SK_ROW_END;

                // Buffer-wide provenance: subkey walks step across members.
                let first_sub = unsafe { row_subkeys.as_mut_ptr().add(first_member) };
                let mut key = ScanKeyData::empty();
                key.sk_flags = SK_ROW_HEADER;
                key.sk_attno = row_subkeys[first_member].sk_attno;
                key.sk_strategy = rc.cmptype as StrategyNumber;
                // sk_subtype/sk_collation/sk_func unused in a header.
                key.sk_argument = ::datum::Datum::from_usize(first_sub as usize);
                scan_keys.push(key);
                continue;
            }
            NodeTag::T_ScalarArrayOpExpr => {
                let saop = clause.as_scalar_array_op_expr().unwrap();
                debug_assert!(!isorderby);
                debug_assert!(saop.useOr);
                let amsearcharray =
                    ::indexam::IndexAmKind::from_relam(index.rd_rel.relam).amsearcharray();
                let mut leftop = saop.args.nth(0);
                if leftop.node_tag() == NodeTag::T_RelabelType {
                    leftop = leftop.as_relabel_type().unwrap().arg;
                }
                let var = leftop
                    .as_var()
                    .filter(|v| v.varno == INDEX_VAR)
                    .unwrap_or_else(|| {
                        types_error::elog_error!("indexqual doesn't have key on left side")
                    });
                let varattno = var.varattno;
                if varattno < 1 || varattno as i32 > indnkeyatts {
                    types_error::elog_error!("bogus index qualification");
                }
                let opfamily = index.rd_opfamily[varattno as usize - 1];
                let (op_strategy, _op_lefttype, op_righttype) =
                    lsyscache::get_op_opfamily_properties(saop.opno, opfamily, false)?;

                let mut rightop = saop.args.nth(1);
                if rightop.node_tag() == NodeTag::T_RelabelType {
                    rightop = rightop.as_relabel_type().unwrap().arg;
                }
                let (flags, scanvalue) = if amsearcharray {
                    // Index AM handles the whole array like a simple operator.
                    match rightop.as_const() {
                        Some(con) => (
                            SK_SEARCHARRAY | if con.constisnull { SK_ISNULL } else { 0 },
                            con.constvalue,
                        ),
                        None => {
                            runtime_keys.push(IndexRuntimeKeyInfo {
                                scan_key: scan_keys.len(),
                                orderby: false,
                                row_member: None,
                                key_expr: ::execexpr::exec_init_expr_subplans(
                                    mcx,
                                    Some(rightop),
                                    params,
                                    sub,
                                )?
                                .expect("runtime key expr compiles"),
                                // The expr yields an array of op_righttype, not op_righttype
                                // itself.
                                key_toastable: true,
                            });
                            (SK_SEARCHARRAY, ::datum::Datum::from_usize(0))
                        }
                    }
                } else if let Some(aks) = array_keys.as_deref_mut() {
                    // Executor expands the array: one rescan per element
                    // (ExecIndexEvalArrayKeys / ExecIndexAdvanceArrayKeys).
                    aks.push(IndexArrayKeyInfo {
                        scan_key: scan_keys.len(),
                        array_expr: ::execexpr::exec_init_expr_subplans(
                            mcx,
                            Some(rightop),
                            params,
                            sub,
                        )?
                        .expect("array key expr compiles"),
                        next_elem: 0,
                        elem_values: PgVec::new_in(mcx),
                        elem_nulls: PgVec::new_in(mcx),
                    });
                    (0, ::datum::Datum::from_usize(0))
                } else {
                    // C elog: skip_nonnative_saop keeps non-native SAOPs off
                    // the plain/ordered scan paths that pass NULL here.
                    types_error::elog_error!(
                        "ScalarArrayOpExpr index qual found where not allowed"
                    );
                };

                let mut key = ScanKeyData::empty();
                key.sk_flags = flags;
                key.sk_attno = varattno;
                key.sk_strategy = op_strategy as StrategyNumber;
                key.sk_subtype = op_righttype;
                key.sk_collation = saop.inputcollid;
                fmgr_core::fmgr_info_into(saop.opfuncid, &mut key.sk_func)?;
                key.sk_argument = scanvalue;
                scan_keys.push(key);
                continue;
            }
            NodeTag::T_NullTest => {
                debug_assert!(!isorderby);
                let nt = clause.as_null_test().unwrap();
                let var = nt
                    .arg
                    .expect("NullTest.arg")
                    .as_var()
                    .filter(|v| v.varno == INDEX_VAR)
                    .unwrap_or_else(|| {
                        types_error::elog_error!("NullTest indexqual has wrong key")
                    });
                let flags = SK_ISNULL
                    | match nt.nulltesttype {
                        types_nodes::primnodes::NullTestType::IS_NULL => SK_SEARCHNULL,
                        types_nodes::primnodes::NullTestType::IS_NOT_NULL => SK_SEARCHNOTNULL,
                    };
                let mut key = ScanKeyData::empty();
                key.sk_flags = flags;
                key.sk_attno = var.varattno;
                key.sk_strategy = 0;
                key.sk_subtype = 0;
                key.sk_collation = 0;
                scan_keys.push(key);
                continue;
            }
            tag => types_error::elog_error!("unsupported indexqual type: {tag:?}"),
        };

        let mut args = op.args.iter();
        let (leftop, rightop) = (args.next(), args.next());

        let mut leftop = leftop.unwrap_or_else(|| panic!("indexqual OpExpr missing left arg"));
        if leftop.node_tag() == NodeTag::T_RelabelType {
            leftop = leftop.as_relabel_type().unwrap().arg;
        }
        let var = leftop
            .as_var()
            .filter(|v| v.varno == INDEX_VAR)
            .unwrap_or_else(|| types_error::elog_error!("indexqual doesn't have key on left side"));
        let varattno = var.varattno;
        if varattno < 1 || varattno as i32 > indnkeyatts {
            types_error::elog_error!("bogus index qualification");
        }

        // Strategy lookup cross-checks that the operator matches the index
        // (ordering operators live in a different amop shelf: isorderby).
        let opfamily = index.rd_opfamily[varattno as usize - 1];
        let (op_strategy, _op_lefttype, op_righttype) =
            lsyscache::get_op_opfamily_properties(op.opno, opfamily, isorderby)?;
        let orderby_flag = if isorderby { SK_ORDER_BY } else { 0 };

        let mut rightop = rightop.unwrap_or_else(|| panic!("indexqual OpExpr missing right arg"));
        if rightop.node_tag() == NodeTag::T_RelabelType {
            rightop = rightop.as_relabel_type().unwrap().arg;
        }
        let (flags, scanvalue) = match rightop.as_const() {
            Some(con) => (
                orderby_flag | if con.constisnull { SK_ISNULL } else { 0 },
                con.constvalue,
            ),
            None => {
                runtime_keys.push(IndexRuntimeKeyInfo {
                    scan_key: scan_keys.len(),
                    orderby: isorderby,
                    row_member: None,
                    key_expr: ::execexpr::exec_init_expr_subplans(mcx, Some(rightop), params, sub)?
                        .expect("runtime key expr compiles"),
                    key_toastable: lsyscache::get_typlen(op_righttype)? == -1,
                });
                (orderby_flag, ::datum::Datum::from_usize(0))
            }
        };

        // ScanKeyEntryInitialize (access/common/scankey.c).
        let mut key = ScanKeyData::empty();
        key.sk_flags = flags;
        key.sk_attno = varattno;
        key.sk_strategy = op_strategy as StrategyNumber;
        key.sk_subtype = op_righttype;
        key.sk_collation = op.inputcollid;
        fmgr_core::fmgr_info_into(op.opfuncid, &mut key.sk_func)?;
        key.sk_argument = scanvalue;
        scan_keys.push(key);
    }

    // The header keys hold raw pointers into this buffer: it lives (and is
    // freed) with the query context, like C's palloc'd subkey array.
    row_subkeys.leak();
    Ok(scan_keys)
}
