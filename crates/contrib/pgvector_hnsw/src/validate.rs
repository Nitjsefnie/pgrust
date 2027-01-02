//! hnswvalidate and ivfflatvalidate, which differ in the support functions of their access methods.

use index_amvalidate::{
    check_amop_signature, check_amproc_signature, identify_opfamily_groups, opclass_lookup_failed,
    opfamily_can_sort_type, AMOP_ORDER,
};
use types_core::{Oid, FLOAT8OID, INTERNALOID};
use types_error::{ErrorLocation, PgResult, ERRCODE_INVALID_OBJECT_DEFINITION, INFO};

/// A support function: what it takes, and whether an operator class has to have it.
#[derive(Clone, Copy)]
pub enum Support {
    Distance,
    Norm,
    TypeInfo,
}

impl Support {
    fn fits(self, proc: Oid, of: Oid) -> PgResult<bool> {
        match self {
            Support::Distance => check_amproc_signature(proc, FLOAT8OID, true, 2, 2, &[of, of]),
            Support::Norm => check_amproc_signature(proc, FLOAT8OID, true, 1, 1, &[of]),
            Support::TypeInfo => {
                check_amproc_signature(proc, INTERNALOID, true, 1, 1, &[INTERNALOID])
            }
        }
    }
}

/// Checks the catalog's rows of an operator class of access method `am`, whose support functions are `support`, the first
/// of them number 1; each fault is an INFO.
pub fn validate(opclass: Oid, am: &str, support: &[Support]) -> PgResult<bool> {
    let context = mcx::MemoryContext::new("pgvector validate");
    let mcx = context.mcx();
    let shape = syscache_seams::lookup_pg_opclass_shape::call(opclass)?;
    let name = syscache_seams::pg_opclass_opcname::call(opclass)?;
    let (Some(shape), Some(name)) = (shape, name) else {
        return Err(opclass_lookup_failed(opclass));
    };
    let (family, of) = (shape.opcfamily, shape.opcintype);
    let family_name =
        lsyscache::get_opfamily_name(mcx, family, false)?.expect("an operator family");
    let (operators, operators_sorted) = syscache_seams::lookup_pg_amop_rows::call(mcx, family)?;
    let (procs, procs_sorted) = syscache_seams::lookup_pg_amproc_rows::call(mcx, family)?;

    let mut valid = true;
    let mut fault = |message: String| {
        valid = false;
        elog::ereport(INFO)
            .errcode(ERRCODE_INVALID_OBJECT_DEFINITION)
            .errmsg(message)
            .finish(ErrorLocation::new(file!(), line!() as i32, "validate"))
    };
    let whose = format!(
        "operator family \"{}\" of access method {am} contains",
        family_name.as_str()
    );
    for row in procs.iter() {
        let proc = || adt_regproc::format_procedure(mcx, row.amproc);
        if row.amproclefttype != row.amprocrighttype {
            fault(format!(
                "{whose} support function {} with different left and right input types",
                proc()?
            ))?;
        }
        if row.amproclefttype != of {
            continue;
        }
        let number = row.amprocnum;
        match usize::try_from(number - 1)
            .ok()
            .and_then(|i| support.get(i))
        {
            None => fault(format!(
                "{whose} function {} with invalid support number {number}",
                proc()?
            ))?,
            Some(support) if !support.fits(row.amproc, of)? => fault(format!(
                "{whose} function {} with wrong signature for support number {number}",
                proc()?
            ))?,
            Some(_) => {}
        }
    }
    for row in operators.iter() {
        let operator = || adt_regproc::format_operator(mcx, row.amopopr);
        if row.amopstrategy != 1 {
            fault(format!(
                "{whose} operator {} with invalid strategy number {}",
                operator()?,
                row.amopstrategy
            ))?;
        }
        if row.amoppurpose != AMOP_ORDER || !opfamily_can_sort_type(row.amopsortfamily, FLOAT8OID)?
        {
            fault(format!(
                "{whose} invalid ORDER BY specification for operator {}",
                operator()?
            ))?;
        }
        if !check_amop_signature(row.amopopr, FLOAT8OID, of, of)? {
            fault(format!(
                "{whose} operator {} with wrong signature",
                operator()?
            ))?;
        }
    }
    let groups = identify_opfamily_groups(mcx, &operators, operators_sorted, &procs, procs_sorted)?;
    let own = groups
        .iter()
        .rfind(|g| g.lefttype == of && g.righttype == of);
    let has = own.map_or(0, |group| group.functionset);
    for (number, support) in (1..).zip(support) {
        if matches!(support, Support::Distance) && has & (1 << number) == 0 {
            // C's message names hnsw for ivfflat too.
            fault(format!(
                "operator class \"{}\" of access method hnsw is missing support function {number}",
                String::from_utf8_lossy(name.name_str())
            ))?;
        }
    }
    Ok(valid)
}
