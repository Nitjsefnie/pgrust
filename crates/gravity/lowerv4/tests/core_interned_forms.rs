//! What a lowering interned lives as long as a program assembled from it: the host resolves a key form by its id while
//! any program names it, and the last program's drop takes the form out of its table (gravity_fn `typesem::interned`).
use gravity_lowerv4_it as common;

use gravity_fn::typesem::{form, with_id};
use gravity_lower::{assemble, compile, Backend};

/// `m6x-032` (`GROUP BY` an int4[] column, keyed by the array type's canonical form) over float4[], a key no other test
/// of the process lowers.
const KEY: (&str, &str) = ("1007", "1021");

/// Whether form `id` resolves, asked on a thread of its own (a thread keeps the last form it resolved).
fn resolves(id: u64) -> bool {
    std::thread::spawn(move || with_id(id, |_| Ok(())).is_ok()).join().unwrap()
}

#[test]
fn an_assembled_program_holds_the_key_forms_its_ir_names() {
    let text = std::fs::read_to_string(common::milestone_dir(6).join("m6x-032.plan")).unwrap().replace(KEY.0, KEY.1);
    let l = common::lower_fixture(&text).expect("a graph").unwrap_or_else(|r| panic!("refused: {r}"));
    let id = form(KEY.1.parse().unwrap()).unwrap().expect("a form").id();
    let bytes = l.interned.bytes;
    assert!(bytes > 0 && resolves(id), "the lowering collected the form");
    let program = |l: &gravity_lower::Lowered| assemble(l, compile(l, Backend::Interp).unwrap());
    let (a, b) = (program(&l), program(&l));
    drop(l);
    drop(a);
    assert!(resolves(id), "a program left of the lowering's holds it");
    assert!(b.held_bytes() > bytes, "and counts it");
    drop(b);
    assert!(!resolves(id), "nothing holds it past the last program");
}
