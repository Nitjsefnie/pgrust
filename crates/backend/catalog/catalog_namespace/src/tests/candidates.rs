use super::*;

fn install_proc_candidates() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        syscache_seams::lookup_pg_proc_name_candidates::set(|mcx, proname| {
            let mut v = mcx::PgVec::new_in(mcx);
            let cand = |oid, nsp, args: &[Oid], variadic, ndefaults| {
                let mut a = mcx::vec_with_capacity_in(mcx, args.len()).unwrap();
                for &t in args {
                    a.push(t);
                }
                syscache_seams::PgProcCandidate {
                    oid,
                    pronamespace: nsp,
                    pronargs: args.len() as i16,
                    pronargdefaults: ndefaults,
                    provariadic: variadic,
                    proargtypes: a,
                }
            };
            match proname {
                "f" => {
                    v.push(cand(9001, PG_CATALOG_NAMESPACE, &[23], InvalidOid, 0));
                    v.push(cand(9002, 9999, &[23], InvalidOid, 0));
                    v.push(cand(9003, PG_CATALOG_NAMESPACE, &[23, 23], InvalidOid, 0));
                }
                "vf" => {
                    v.push(cand(9004, PG_CATALOG_NAMESPACE, &[2277], 2283, 0));
                }
                "pf" => {
                    v.push(cand(9005, PG_CATALOG_NAMESPACE, &[23], InvalidOid, 0));
                    v.push(cand(9006, PG_CATALOG_NAMESPACE, &[1007], 23, 0));
                }
                "df" => {
                    v.push(cand(9007, PG_CATALOG_NAMESPACE, &[23], InvalidOid, 0));
                    v.push(cand(9008, PG_CATALOG_NAMESPACE, &[23, 23], InvalidOid, 1));
                }
                "amb" => {
                    v.push(cand(9010, PG_CATALOG_NAMESPACE, &[23, 1007], 23, 0));
                    v.push(cand(9011, PG_CATALOG_NAMESPACE, &[1007], 23, 0));
                }
                "twice" => {
                    v.push(cand(9030, PG_CATALOG_NAMESPACE, &[23], InvalidOid, 0));
                    v.push(cand(9031, PG_CATALOG_NAMESPACE, &[25], InvalidOid, 0));
                    v.push(cand(9032, NS_PUBLIC, &[25], InvalidOid, 0));
                    v.push(cand(9033, NS_PUBLIC, &[20], InvalidOid, 0));
                }
                "nf" => {
                    v.push(cand(
                        9020,
                        PG_CATALOG_NAMESPACE,
                        &[23, 25, 23],
                        InvalidOid,
                        1,
                    ));
                }
                "outp" => {
                    v.push(cand(9021, PG_CATALOG_NAMESPACE, &[23], InvalidOid, 0));
                }
                _ => {}
            }
            Ok(v)
        });
        fn strs<'m>(mcx: mcx::Mcx<'m>, names: &[&str]) -> mcx::PgVec<'m, mcx::PgString<'m>> {
            let mut v = mcx::PgVec::new_in(mcx);
            for n in names {
                v.push(mcx::PgString::from_str_in(n, mcx).unwrap());
            }
            v
        }
        fn oids<'m>(mcx: mcx::Mcx<'m>, types: &[Oid]) -> mcx::PgVec<'m, Oid> {
            let mut v = mcx::vec_with_capacity_in(mcx, types.len()).unwrap();
            v.extend_from_slice(types);
            v
        }
        fn modes<'m>(mcx: mcx::Mcx<'m>, ms: &[u8]) -> mcx::PgVec<'m, i8> {
            let mut v = mcx::vec_with_capacity_in(mcx, ms.len()).unwrap();
            for &m in ms {
                v.push(m as i8);
            }
            v
        }
        syscache_seams::pg_proc_result_arrays::set(|mcx, funcid| {
            Ok(match funcid {
                9020 => Some(syscache_seams::PgProcResultArraysShape {
                    proallargtypes: None,
                    proargmodes: None,
                    proargnames: Some(strs(mcx, &["a", "b", "c"])),
                }),
                9021 => Some(syscache_seams::PgProcResultArraysShape {
                    proallargtypes: Some(oids(mcx, &[23, 25])),
                    proargmodes: Some(modes(mcx, b"io")),
                    proargnames: Some(strs(mcx, &["a", "b"])),
                }),
                _ => None,
            })
        });
    });
}

#[test]
fn funcname_candidates_filter_arity_and_visibility() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["f"], 1, &[], true, true).unwrap();
    // 9002 is in an off-path namespace; 9003 has the wrong arity.
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9001);
    assert_eq!(cands[0].args.as_slice(), &[23]);
}

#[test]
fn variadic_candidate_expands() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["vf"], 3, &[], true, true).unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9004);
    assert_eq!(cands[0].nargs, 3);
    assert_eq!(cands[0].nvargs, 3);
    assert_eq!(cands[0].va_elem_type, 2283);
    assert_eq!(cands[0].args.as_slice(), &[2283, 2283, 2283]);

    // expand_variadic=false: the raw signature.
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["vf"], 1, &[], false, true).unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].nvargs, 0);
    assert_eq!(cands[0].args.as_slice(), &[2277]);
}

#[test]
fn nonvariadic_masks_variadic_with_same_expansion() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["pf"], 1, &[], true, true).unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9005);
    assert_eq!(cands[0].nvargs, 0);
}

#[test]
fn defaults_candidate_conflicts_with_exact_arity_sibling() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    // C's own ambiguity example: f(int) vs f(int, int DEFAULT ...) at one
    // arg — dedup ignores defaulted args, preference is undecidable.
    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["df"], 1, &[], true, true).unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, InvalidOid);
    assert_eq!(cands[0].args.as_slice(), &[23]);

    // At two args only the defaulted signature matches; no expansion needed.
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["df"], 2, &[], true, true).unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9008);
    assert_eq!(cands[0].ndargs, 0);
}

#[test]
fn the_earlier_schema_hides_the_same_arguments_of_a_later_one() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["twice"], 1, &[], true, true).unwrap();
    let oids: Vec<Oid> = cands.iter().map(|c| c.oid).collect();
    assert_eq!(oids, [9033, 9031, 9030]);
}

#[test]
fn undecidable_duplicate_marked_ambiguous() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    // f(int, VARIADIC int[]) vs f(VARIADIC int[]) at 2 args: C marks the
    // surviving entry InvalidOid (parse_func turns it into "not unique").
    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidates(ctx.mcx(), &["amb"], 2, &[], true, true).unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, InvalidOid);
    assert_eq!(cands[0].args.as_slice(), &[23, 23]);
}

#[test]
fn named_notation_builds_argnumbers_mapping() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    // nf(a int, b text, c int DEFAULT ...): nf(1, c => 2, b => 't').
    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["nf"],
        3,
        &["c", "b"],
        true,
        true,
        false,
        false,
    )
    .unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9020);
    assert_eq!(cands[0].nargs, 3);
    assert_eq!(cands[0].ndargs, 0);
    assert_eq!(cands[0].argnumbers.as_ref().unwrap().as_slice(), &[0, 2, 1]);
    assert_eq!(cands[0].args.as_slice(), &[23, 23, 25]);
}

#[test]
fn named_notation_fills_defaults_after_supplied_args() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    // nf(1, b => 't'): c is defaulted, mapped after the supplied arguments.
    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["nf"],
        2,
        &["b"],
        true,
        true,
        false,
        false,
    )
    .unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9020);
    assert_eq!(cands[0].nargs, 3);
    assert_eq!(cands[0].ndargs, 1);
    assert_eq!(cands[0].argnumbers.as_ref().unwrap().as_slice(), &[0, 1, 2]);
    assert_eq!(cands[0].args.as_slice(), &[23, 25, 23]);

    // b unsupplied and undefaulted: no candidate.
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["nf"],
        2,
        &["c"],
        true,
        true,
        false,
        false,
    )
    .unwrap();
    assert!(cands.is_empty());

    // Unknown parameter name: no candidate.
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["nf"],
        3,
        &["z", "b"],
        true,
        true,
        false,
        false,
    )
    .unwrap();
    assert!(cands.is_empty());

    // A named argument colliding with a positional one: no candidate.
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["nf"],
        3,
        &["a", "b"],
        true,
        true,
        false,
        false,
    )
    .unwrap();
    assert!(cands.is_empty());
}

#[test]
fn include_out_arguments_substitutes_proallargtypes() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    // outp(a int, OUT b text): pronargs 1 in proargtypes, 2 with OUT args.
    let ctx = MemoryContext::new("t");
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["outp"],
        2,
        &[],
        false,
        false,
        true,
        false,
    )
    .unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9021);
    assert_eq!(cands[0].nargs, 2);
    assert_eq!(cands[0].nominal_nargs, 2);
    assert_eq!(cands[0].args.as_slice(), &[23, 25]);
    assert!(cands[0].argnumbers.is_none());

    // Without include_out_arguments the OUT column is invisible.
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["outp"],
        2,
        &[],
        false,
        false,
        false,
        false,
    )
    .unwrap();
    assert!(cands.is_empty());

    // Named notation against proallargtypes positions (b is an OUT arg).
    let cands = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["outp"],
        2,
        &["b"],
        false,
        false,
        true,
        false,
    )
    .unwrap();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].oid, 9021);
    assert_eq!(cands[0].argnumbers.as_ref().unwrap().as_slice(), &[0, 1]);
    assert_eq!(cands[0].args.as_slice(), &[23, 25]);
}

// namespace.c:4428-4432: a hot-standby session never creates its temp
// namespace (ERRCODE_READ_ONLY_SQL_TRANSACTION), checked right after the
// database ACL and before any pg_temp_N lookup.
#[test]
fn funcname_candidates_arrays_miss_is_an_error_not_a_panic() {
    install_fakes();
    install_proc_candidates();
    set_search_path("public");

    let ctx = MemoryContext::new("t");
    // Named notation forces the array re-probe; the fake holds no arrays for
    // 9001 (the PROCOID miss).
    let err = crate::FuncnameGetCandidatesExtended(
        ctx.mcx(),
        &["f"],
        1,
        &["a"],
        true,
        true,
        false,
        false,
    )
    .err()
    .expect("a vanished pg_proc row must be reported as an error");
    assert_eq!(err.message(), "cache lookup failed for function 9001");
}
