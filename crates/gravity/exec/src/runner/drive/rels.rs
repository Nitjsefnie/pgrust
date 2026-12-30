//! Which relations of a program over several sites give their parts back as they are read (drive.rs `part_release`).
use super::{codes_only, PartRelease};
use gravity_program::Program;

/// D3823 (R3b): site `s` is read once by claim: exactly one pipeline drives it, claiming Source (an eligible one), with no
/// two-pass admit (pass 2 reads the parts again), and no rerun set runs that pipeline again. A site no pipeline drives (a
/// nest's inner sought per outer row) is not.
fn read_once(program: &Program, s: usize) -> bool {
    let reruns = |i: usize| {
        program
            .v4
            .as_deref()
            .is_some_and(|v| u16::try_from(i).is_ok_and(|i| v.lifetimes.member(i).is_some()))
    };
    let mut drivers = program
        .pipelines
        .iter()
        .enumerate()
        .filter(|(_, p)| usize::try_from(p.driving_site).ok() == Some(s));
    let Some((i, p)) = drivers.next() else {
        return false;
    };
    drivers.next().is_none()
        && p.is_eligible()
        && matches!(p.claims, gravity_program::ClaimKind::Source)
        && p.admit.is_none()
        && !reruns(i)
}

/// D3823 (R3b): the relations of a program over several sites whose every site is read once (`read_once`), each with its
/// readers (the sites over it) and whether its dictionaries go with its parts (D3823: the pipeline driving each of its
/// sites ends in a breaker that keeps code words, `mempolicy::release::dicts_go_with_part`); `Off` when there is none.
pub(super) fn rels_read_once(program: &Program) -> PartRelease {
    let mut rels: Vec<(u32, u32, bool)> = Vec::new(); // alloc: Exec
    let mut out: Vec<u32> = Vec::new(); // alloc: Exec
    for (s, d) in program.sites.iter().enumerate() {
        if d.relation == 0 || out.contains(&d.relation) || crate::ops::sort::fetch::by_rowid(d) {
            continue;
        }
        if !read_once(program, s) {
            out.push(d.relation);
            rels.retain(|r| r.0 != d.relation);
            continue;
        }
        let dicts = codes_only(program, s);
        match rels.iter_mut().find(|r| r.0 == d.relation) {
            Some(r) => {
                r.1 += 1;
                r.2 &= dicts;
            }
            None => rels.push((d.relation, 1, dicts)),
        }
    }
    if rels.is_empty() {
        PartRelease::Off
    } else {
        PartRelease::Rels(rels.into_boxed_slice())
    }
}
