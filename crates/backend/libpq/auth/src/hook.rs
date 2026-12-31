//! `ClientAuthentication_hook`: contrib/auth_delay's.
use std::sync::OnceLock;

use types_error::PgResult;
use types_startup::Port;

type Hook = fn(&Port, i32) -> PgResult<()>;

static HOOK: OnceLock<Hook> = OnceLock::new();

pub fn install_client_authentication_hook(hook: Hook) {
    let _ = HOOK.set(hook);
}

pub(crate) fn run(port: &Port, status: i32) -> PgResult<()> {
    HOOK.get().map_or(Ok(()), |hook| hook(port, status))
}
