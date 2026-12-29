use types_tuple::tupdesc::FormData_pg_attribute;

use super::*;

/// The columns `needed` asks for that `atts` has dropped, as parts of the schema `stored_fp` hold them.
pub(crate) fn dropped_columns(
    atts: &[FormData_pg_attribute],
    needed: &[bool],
    stored_fp: u64,
) -> Vec<ColSchema> {
    let asked =
        |i: usize| needed.get(i) == Some(&true) && atts.get(i).is_some_and(|a| a.attisdropped);
    if !(0..needed.len()).any(asked) {
        return Vec::new();
    }
    let stored = crate::fastadd::schema_of(stored_fp);
    let stored = stored.iter().flat_map(|s| s.iter());
    let gone = stored.filter(|c| asked(c.attno as usize - 1));
    gone.copied().collect() // alloc: Cold
}

impl PgrcScanDescData<'_> {
    /// The [`dropped_columns`] of each part join the scan's; a part without one reads NULL there.
    pub(super) fn add_dropped(&mut self, needed: &[bool]) {
        let Some(gen_fp) = self.gen.as_ref().map(|g| g.schema_fp) else {
            return;
        };
        let fp_of = |p: &ScanPart| p.expect.schema_fingerprint.unwrap_or(gen_fp);
        let mut seen = None;
        for i in 0..self.parts.len() {
            let fp = fp_of(&self.parts[i]);
            if seen.replace(fp) == Some(fp) {
                continue;
            }
            for col in dropped_columns(&self.rs_base.rs_rd.rd_att.attrs, needed, fp) {
                if self.schemas.iter().any(|s| s.attno == col.attno) {
                    continue;
                }
                let n = self.schemas.len();
                for p in &mut self.parts {
                    let schema = crate::fastadd::schema_of(fp_of(p));
                    let held = schema.is_some_and(|s| s.iter().any(|s| s.same_storage(&col)));
                    if !held || p.present.is_some() {
                        let was = |c: usize| p.present.as_ref().is_none_or(|v| v[c]);
                        let all = (0..n).map(was).chain([held]);
                        p.present = Some(all.collect()); // alloc: Cold
                    }
                }
                while self.fills.len() <= n {
                    self.fills.push(crate::fastadd::Fill::Null); // alloc: Cold
                }
                let owner = stmt_owner_of(memledger::charge::context().0);
                self.schemas.push(col); // alloc: Cold
                self.cols.push(ColBuf::charged(owner)); // alloc: Cold
                self.cursors.push(None); // alloc: Cold
                self.needed_mask.push(false); // alloc: Cold
            }
        }
    }
}
