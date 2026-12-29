use gravity_driver::{
    install_spill_factory, Result, RunReader, SpillFactory, SpillFile, SpillSet, SpillTable,
};

struct Factory;
struct Set;
#[derive(Default)]
struct Lengths(Vec<(u32, usize)>);

impl SpillFactory for Factory {
    fn create(&self) -> Result<Box<dyn SpillSet>> {
        Ok(Box::new(Set))
    }
}

impl SpillSet for Set {
    fn open(&mut self, _: &str, _: u64, _: usize, _: u32) -> Result<Box<dyn SpillFile>> {
        Ok(Box::<Lengths>::default())
    }
}

impl SpillFile for Lengths {
    fn write_epoch(&mut self, parts: &[(u32, &[u8])]) -> Result<()> {
        self.0.extend(parts.iter().map(|(p, b)| (*p, b.len())));
        Ok(())
    }
    fn read_part(&self, _: u32, _: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        Ok(())
    }
    fn open_part(&self, _: u32) -> Result<Option<Box<dyn RunReader>>> {
        Ok(None)
    }
    fn spilled_bytes(&self) -> u64 {
        0
    }
    fn part_bytes(&self, part: u32) -> u64 {
        let of = |&&(p, _): &&(u32, usize)| p == part;
        self.0.iter().filter(of).map(|e| e.1 as u64).sum()
    }
}

/// A partition's reload takes room for what every owner wrote of it, over all their epochs.
#[test]
fn a_partitions_length_is_every_owners() {
    assert!(install_spill_factory(&Factory));
    let mut t = SpillTable::with_slots(1);
    t.provision(3);
    for (owner, part, bytes) in [(0, 5, 100), (2, 5, 40), (2, 4, 7), (0, 5, 60)] {
        t.stage_put(0, owner, 3, part, &vec![1; bytes]).unwrap();
        t.stage_flush(0, owner, 3).unwrap();
    }
    let len = |part| t.stored_bytes(0, part).unwrap();
    assert_eq!((len(5), len(4), len(3)), (200, 7, 0));
}
