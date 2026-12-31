//! contrib/auth_delay (auth_delay.c): a pause before an authentication failure is reported, against password guessing.
//! It takes effect through shared_preload_libraries: a LOAD comes after the authentication.
use guc_tables::{vars, GucDefaultValue, GucIntSetting, GucSetting, GucVarAccessors};
use types_error::PgResult;
use types_guc::{CUSTOM_OPTIONS, GUC_UNIT_MS, PGC_SIGHUP};
use types_startup::Port;
use types_storage::waiteventset::{WL_EXIT_ON_PM_DEATH, WL_LATCH_SET, WL_TIMEOUT};

const LIBRARY: &str = "auth_delay";
const WAIT_EVENT_PG_SLEEP: u32 = waitevent::PG_WAIT_TIMEOUT | 2;

guc_tables::session_guc_cluster!(DelayGucs, DELAY_GUCS: (milliseconds_cell, i32, milliseconds, set_milliseconds, 0),);

static MILLISECONDS: GucSetting = GucSetting::Int(GucIntSetting {
    name: "auth_delay.milliseconds",
    context: PGC_SIGHUP,
    group: CUSTOM_OPTIONS,
    short_desc: Some("Milliseconds to delay before reporting authentication failure"),
    long_desc: None,
    flags: GUC_UNIT_MS,
    variable: &vars::auth_delay_milliseconds,
    boot_val: GucDefaultValue::Int(0),
    min: 0,
    max: i32::MAX / 1000,
    check_hook: None,
    assign_hook: None,
    show_hook: None,
});

/// `auth_delay_checks`. The wait ends early as a statement's does: at a shutdown, or at authentication_timeout.
fn auth_delay_checks(_port: &Port, status: i32) -> PgResult<()> {
    if status == auth::STATUS_OK || !dfmgr::is_loaded(LIBRARY) {
        return Ok(());
    }
    let now = timestamp_seams::get_current_timestamp::call;
    let end = now() + i64::from(milliseconds()) * 1000;
    loop {
        postgres_seams::check_for_interrupts::call()?;
        let left = end - now();
        if left <= 0 {
            return Ok(());
        }
        let events = WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH;
        latch_seams::wait_latch_my_latch::call(events, (left + 999) / 1000, WAIT_EVENT_PG_SLEEP);
        latch_seams::reset_latch_my_latch::call();
    }
}

fn pg_init() -> PgResult<()> {
    guc::DefineCustomVariable(MILLISECONDS)?;
    guc::MarkGUCPrefixReserved(LIBRARY);
    Ok(())
}

pub fn init_seams() {
    vars::auth_delay_milliseconds.install(GucVarAccessors {
        get: milliseconds,
        set: set_milliseconds,
    });
    auth::install_client_authentication_hook(auth_delay_checks);
    dfmgr::register_builtin_library(dfmgr::BuiltinLibraryEntry {
        name: LIBRARY,
        lookup: |_| None,
        pg_init: Some(pg_init),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

    static CLOCK: AtomicI64 = AtomicI64::new(0);

    #[test]
    fn a_failure_waits_where_the_module_is_loaded() {
        timestamp_seams::get_current_timestamp::set(|| CLOCK.load(Relaxed));
        postgres_seams::check_for_interrupts::set(|| Ok(()));
        latch_seams::reset_latch_my_latch::set(|| ());
        // the latch is set now and then: no wait is longer than 400 ms
        latch_seams::wait_latch_my_latch::set(|_, ms, _| {
            CLOCK.fetch_add(ms.min(400) * 1000, Relaxed);
            0
        });
        let raddr = ip::SockAddr::zeroed();
        let port = Port::new(&types_startup::ClientSocket { sock: -1, raddr });
        let waited = |status| {
            let from = CLOCK.load(Relaxed);
            auth_delay_checks(&port, status).unwrap();
            (CLOCK.load(Relaxed) - from) / 1000
        };
        set_milliseconds(1500);
        assert_eq!(waited(auth::STATUS_ERROR), 0);
        dfmgr::register_builtin_library(dfmgr::BuiltinLibraryEntry {
            name: LIBRARY,
            lookup: |_| None,
            pg_init: None,
        });
        let dir = std::env::temp_dir().join(format!("auth_delay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(LIBRARY);
        std::fs::write(&file, "").unwrap();
        dfmgr::load_file(file.to_str().unwrap(), false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            (
                waited(auth::STATUS_ERROR),
                waited(auth::STATUS_EOF),
                waited(auth::STATUS_OK)
            ),
            (1500, 1500, 0)
        );
    }
}
