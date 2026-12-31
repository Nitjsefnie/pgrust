use super::*;

/// About what a run gives back at once: only whole pages go.
pub(super) const GIVE_BYTES: u64 = 32 << 10;

/// Per group of parts: those not merged yet.
#[derive(Default)]
pub(super) struct Groups {
    left: Vec<u32>,
    each: usize,
}

impl Groups {
    pub(super) fn new(run_bytes: u64, parts: usize) -> Groups {
        let share = (run_bytes / parts as u64).max(1);
        let each = GIVE_BYTES.div_ceil(share).next_power_of_two();
        let each = each.min(parts as u64 / 8).max(1) as usize;
        let left = vec![each as u32; parts / each]; // alloc: Exec
        Groups { left, each }
    }

    /// The parts of `part`'s group once it is the last of them.
    fn merged(&mut self, part: usize) -> Option<(usize, usize)> {
        let g = part / self.each;
        self.left[g] -= 1;
        (self.left[g] == 0).then_some((g * self.each, (g + 1) * self.each))
    }
}

impl Resident {
    /// `spilled` put to `slot`'s stream; its workers' regions, whose rows all lie there, go back before they are merged.
    pub(super) fn put_and_give(
        &self,
        exec: &mut Exec,
        slot: u8,
        spilled: Vec<(usize, usize)>,
    ) -> Option<Result<()>> {
        let put = (!spilled.is_empty()).then(|| self.put_over(exec, slot, spilled));
        if exec.node().sort_runs(slot) > 0 {
            exec.node_mut().drop_shares();
        }
        put
    }

    /// The rows copied for a merged group, and a var row's copies where its run lays them in its rows' order.
    pub(super) fn give_back(
        &self,
        part: u32,
        plan: PartitionPlan,
        partials: &[Partial<'_>],
        give: &mut dyn FnMut(*const u8, usize),
    ) {
        let (rb, parts) = (plan.record as usize, 1usize << plan.pbits);
        let cut = || self.cut.lock().unwrap_or_else(|e| e.into_inner());
        let Some((from, to)) = cut().groups.merged(part as usize) else {
            return;
        };
        let slice = |r: usize| {
            let c = cut();
            let &(base, _) = c.runs.get(r)?;
            let bytes = c.vsum.get(r * parts + from..r * parts + to);
            let copies = c.shape.zip(bytes.map(|v| v.iter().sum::<u64>()));
            let at = |p: usize| c.at[r * (parts + 1) + p] as usize;
            Some((base, at(from), at(to), copies))
        };
        for (base, lo, hi, copies) in (0..).map_while(slice) {
            if let Some((s, bytes)) = copies.filter(|_| raw::copies_in_order(partials, base)) {
                if let Some(at) = raw::first_copy(&s, base + lo * rb, (hi - lo) as u32) {
                    give(at, bytes as usize);
                }
            }
            give((base + lo * rb) as *const u8, (hi - lo) * rb);
        }
    }
}
