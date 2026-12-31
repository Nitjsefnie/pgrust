//! Errors of window functions and their frames (nodeWindowAgg.c, windowfuncs.c).

use super::*;

// eval_windowfunction (nodeWindowAgg.c:1050): a stored parse tree may carry
// more arguments than this build's FUNC_MAX_ARGS.
#[cold]
#[inline(never)]
pub(super) fn too_many_window_fn_arguments() -> Box<PgError> {
    Box::new(
        PgError::error(format!(
            "cannot pass more than {} arguments to a function",
            ::types_core::FUNC_MAX_ARGS
        ))
        .with_sqlstate(::types_error::ERRCODE_TOO_MANY_ARGUMENTS),
    )
}

#[cold]
#[inline(never)]
pub(super) fn too_many_window_agg_arguments() -> Box<PgError> {
    Box::new(
        PgError::error(format!(
            "aggregates cannot have more than {} arguments",
            ::types_core::FUNC_MAX_ARGS - 1
        ))
        .with_sqlstate(::types_error::ERRCODE_TOO_MANY_ARGUMENTS),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn wfunc_lookup_failed(fnoid: Oid) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "cache lookup failed for aggregate {fnoid}"
    )))
}

// initialize_peragg (nodeWindowAgg.c:2957): the selected finalfn isn't
// read-only, so the aggregate can't run as a window function.
#[cold]
#[inline(never)]
pub(super) fn wfunc_not_window_capable<'mcx>(
    mcx: ::mcx::Mcx<'mcx>,
    fnoid: Oid,
) -> PgResult<Box<PgError>> {
    let name = ::regproc::format_procedure(mcx, fnoid)?;
    Ok(Box::new(
        PgError::error(format!(
            "aggregate function {name} does not support use as a window function"
        ))
        .with_sqlstate(::types_error::ERRCODE_FEATURE_NOT_SUPPORTED),
    ))
}

// initialize_peragg (nodeWindowAgg.c:3038): strict transfn + NULL initval
// needs the first input binary-coercible to the transtype.
#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn wfunc_incompatible_trans_type(fnoid: Oid) -> Box<PgError> {
    Box::new(
        PgError::error(format!(
            "aggregate {fnoid} needs to have compatible input type and transition type"
        ))
        .with_sqlstate(::types_error::ERRCODE_INVALID_FUNCTION_DEFINITION),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn wfunc_strictness_mismatch() -> Box<PgError> {
    Box::new(
        PgError::error(
            "strictness of aggregate's forward and inverse transition functions must match"
                .to_string(),
        )
        .with_sqlstate(::types_error::ERRCODE_INVALID_FUNCTION_DEFINITION),
    )
}

#[cold]
#[inline(never)]
pub(super) fn ntile_arg_error() -> Box<PgError> {
    Box::new(
        PgError::error("argument of ntile must be greater than zero".to_string())
            .with_sqlstate(::types_error::ERRCODE_INVALID_ARGUMENT_FOR_NTILE),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn nth_value_arg_error() -> Box<PgError> {
    Box::new(
        PgError::error("argument of nth_value must be greater than zero".to_string())
            .with_sqlstate(::types_error::ERRCODE_INVALID_ARGUMENT_FOR_NTH_VALUE),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn frame_offset_null(starting: bool) -> Box<PgError> {
    let which = if starting { "starting" } else { "ending" };
    Box::new(
        PgError::error(format!("frame {which} offset must not be null"))
            .with_sqlstate(::types_error::ERRCODE_NULL_VALUE_NOT_ALLOWED),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn frame_offset_negative(starting: bool) -> Box<PgError> {
    let which = if starting { "starting" } else { "ending" };
    Box::new(
        PgError::error(format!("frame {which} offset must not be negative"))
            .with_sqlstate(::types_error::ERRCODE_INVALID_PRECEDING_OR_FOLLOWING_SIZE),
    )
}

#[track_caller]
#[cold]
#[inline(never)]
pub(super) fn moving_transfn_returned_null() -> Box<PgError> {
    Box::new(
        PgError::error("moving-aggregate transition function must not return null".to_string())
            .with_sqlstate(::types_error::ERRCODE_NULL_VALUE_NOT_ALLOWED),
    )
}
