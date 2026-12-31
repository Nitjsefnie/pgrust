//! Every execmain seam that takes a `QueryDescHandle` is routed by the Gravity entry (`admit/entry/mod.rs`, `es::<seam>::set(..)`):
//! an entry handle in an unrouted one panics as a stale handle and aborts the backend.

fn handle_seams(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in src.split("seam_core::seam!(").skip(1) {
        let Some(at) = chunk.find("pub fn ") else { continue };
        let rest = &chunk[at + "pub fn ".len()..];
        let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        let after = &rest[name.len()..];
        let Some(open) = after.find('(') else { continue };
        let (mut depth, mut end) = (0usize, None);
        for (i, c) in after[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let params = &after[open..end.expect("a seam's parameter list closes")];
        if params.contains("QueryDescHandle") {
            out.push(name);
        }
    }
    out
}

#[test]
fn the_entry_routes_every_query_desc_handle_seam() {
    let root = gravity_lint::gravity_root();
    let seams = std::fs::read_to_string(root.join("../backend/executor/execmain_seams/src/lib.rs")).unwrap();
    let entry = std::fs::read_to_string(root.join("exec/src/admit/entry/mod.rs")).unwrap();
    let names = handle_seams(&seams);
    assert!(names.len() >= 40, "the seam scan found only {} handle seams", names.len());
    let missing: Vec<_> = names
        .iter()
        .filter(|n| !entry.contains(&format!("es::{n}::set(")))
        .collect();
    assert!(missing.is_empty(), "execmain seams taking a QueryDescHandle that the Gravity entry does not route: {missing:?}");
}
