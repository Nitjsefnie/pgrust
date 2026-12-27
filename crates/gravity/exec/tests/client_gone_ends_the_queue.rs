//! A statement queued for its memory grant whose client has gone ends the session instead of keeping its connection slot
//! until the grant comes; one whose client is there waits on. Its own binary: it arms the process-wide grant pool and
//! installs the backend's seams.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gravity_driver::{Grant, POOL};
use gravity_exec::inputs::knobs::grant::admit_waiting;
use init_small::globals as g;

const MIB: u64 = 1 << 20;
static CONNECTED: AtomicBool = AtomicBool::new(true);

#[test]
fn a_queued_statement_ends_with_its_client() {
    pqcomm_seams::pq_check_connection::set(|| Ok(CONNECTED.load(Ordering::SeqCst)));
    postgres_seams::interrupts_pending::set(|| g::InterruptPending() && g::InterruptsCanBeProcessed());
    postgres_seams::check_for_interrupts::set(|| match g::ClientConnectionLost() {
        true => Err(Box::new(types_error::PgError::error("connection to client lost"))),
        false => Ok(()),
    });
    POOL.gate(0);
    POOL.arm(256 * MIB);
    let (held_tx, held) = std::sync::mpsc::channel();
    let (end, end_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let r = POOL.admit_need_until(Grant::of(240 * MIB), &|g: Grant| g.bytes, Duration::from_millis(100), &|| false).expect("the holder is admitted");
        held_tx.send(()).unwrap();
        end_rx.recv().unwrap();
        drop(r);
    });
    held.recv().unwrap();
    let ask = |wait| std::thread::spawn(move || {
        elog::config::set_where_to_send_output(types_dest::CommandDest::Remote);
        let t0 = Instant::now();
        let r = admit_waiting(&POOL, Grant::of(128 * MIB), &|g: Grant| g.bytes, wait);
        (r.map(|r| r.is_ok()).map_err(|e| e.message().to_string()), t0.elapsed()) // alloc: Cold
    }).join().unwrap();
    let there = ask(Duration::from_millis(1500));
    CONNECTED.store(false, Ordering::SeqCst);
    let gone = ask(Duration::from_secs(20));
    end.send(()).unwrap();
    holder.join().unwrap();
    POOL.arm(0);
    assert_eq!(there.0, Ok(false), "refused at the end of its wait");
    assert!(there.1 >= Duration::from_millis(1400), "it waited for the holder ({:?})", there.1);
    assert_eq!(gone.0, Err("connection to client lost".to_string())); // alloc: Cold
    assert!(gone.1 < Duration::from_secs(5), "at a look, not at the wait's end ({:?})", gone.1);
}
