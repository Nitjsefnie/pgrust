use super::*;

pub fn create(slot: RelSlot, dir: &str) {
    // a partitioned table
    if slot.2 == 0 {
        return;
    }
    let mut c = pgsync::lock(&CATALOG);
    c.rels.entry(slot).or_insert_with(|| RelEntry::new(dir)); // alloc: Cold
    c.dirs.insert(dir.to_string(), slot); // alloc: Cold
    drop(c);
    fire(&SlotEvent::Created(slot, dir));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relation_without_storage_gets_no_entry() {
        create((0, 0, 0), "pg_tblspc/0/pgrc_0");
        assert!(!contains((0, 0, 0)));
    }
}
