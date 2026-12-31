//! The columns a write changes and the maps between a partition's row type and the root's (execUtils.c).

use ::executils::EStateData;
use ::tableam_vocab::LockTupleMode;
use ::types_error::PgResult;
use ::types_nodes::bitmapset::Bitmapset;
use ::types_tuple::htup::FirstLowInvalidHeapAttributeNumber as LOWEST;

use super::state::{ModifyNode, RelId};

impl<'mcx> ModifyNode<'mcx> {
    /// `ExecGetChildToRootMap`, resolved.
    pub(super) fn map_to_root(&mut self, estate: &EStateData<'mcx>, id: RelId) -> PgResult<()> {
        let r = self.r(id);
        if r.to_root.is_none() {
            let map = if r.child {
                let root = &self.r(RelId::Root).rel;
                ::tupdesc::build_attrmap_by_name_if_req(
                    estate.es_query_cxt,
                    &r.rel.rd_att,
                    &root.rd_att,
                    false,
                )?
            } else {
                None
            };
            self.r_mut(id).to_root = Some(map);
        }
        Ok(())
    }

    /// `ExecGetRootToChildMap`, resolved. A child that is no partition may have columns the root lacks.
    pub(super) fn map_from_root(&mut self, estate: &EStateData<'mcx>, id: RelId) -> PgResult<()> {
        let r = self.r(id);
        if r.from_root.is_none() {
            let map = if r.child {
                let root = &self.r(RelId::Root).rel;
                ::tupdesc::build_attrmap_by_name_if_req(
                    estate.es_query_cxt,
                    &root.rd_att,
                    &r.rel.rd_att,
                    !r.rel.rd_rel.relispartition,
                )?
            } else {
                None
            };
            self.r_mut(id).from_root = Some(map);
        }
        Ok(())
    }

    /// `ExecGetUpdatedCols`: the columns the statement sets, by the relation's own numbers.
    pub(super) fn set_columns(
        &mut self,
        estate: &EStateData<'mcx>,
        id: RelId,
    ) -> PgResult<Bitmapset<'mcx>> {
        let mcx = estate.es_query_cxt;
        let Some(named) = named(estate, self.r(RelId::Root).rti) else {
            return Ok(Bitmapset::empty());
        };
        self.map_from_root(estate, id)?;
        match self.r(id).from_root.as_ref().expect("resolved above") {
            None => named.updatedCols.clone_in(mcx),
            Some(map) => {
                let mut out = Bitmapset::empty();
                for column in LOWEST..=map.len() as i32 {
                    let from = match column {
                        c if c < 0 => c,
                        0 => continue,
                        c => i32::from(map[c as usize - 1]),
                    };
                    if from != 0 && named.updatedCols.is_member(from - LOWEST) {
                        out.add_member(mcx, column - LOWEST)?;
                    }
                }
                Ok(out)
            }
        }
    }

    /// `ExecGetAllUpdatedCols`, resolved into the relation's `updated`: the generated columns with them.
    pub(super) fn resolve_updated(&mut self, estate: &EStateData<'mcx>, id: RelId) -> PgResult<()> {
        if self.r(id).updated.is_none() {
            let mut columns = self.set_columns(estate, id)?;
            let r = self.r_mut(id);
            let before = r
                .trigdesc
                .as_ref()
                .is_some_and(|t| t.trig_update_before_row);
            ::nodemodifytable::add_generated_extra_updated_cols(
                estate.es_query_cxt,
                &r.rel,
                before,
                &mut columns,
            )?;
            r.updated = Some(columns);
        }
        Ok(())
    }

    /// `ExecUpdateLockMode`.
    pub(super) fn update_lock(
        &mut self,
        estate: &EStateData<'mcx>,
        id: RelId,
    ) -> PgResult<LockTupleMode> {
        self.resolve_updated(estate, id)?;
        let r = self.r(id);
        let columns = r.updated.as_ref().expect("resolved above");
        let keys = ::relcache_seams::relation_get_index_attr_bitmap::call(r.rel.rd_id)?;
        let key = keys
            .key
            .iter()
            .any(|&c| columns.is_member(i32::from(c) - LOWEST));
        Ok(if key {
            LockTupleMode::LockTupleExclusive
        } else {
            LockTupleMode::LockTupleNoKeyExclusive
        })
    }
}

/// `GetResultRTEPermissionInfo`.
pub(super) fn named<'mcx>(
    estate: &EStateData<'mcx>,
    rti: u32,
) -> Option<&'mcx ::types_nodes::parsenodes::RTEPermissionInfo<'mcx>> {
    let at = estate.exec_rt_fetch(rti).perminfoindex as usize;
    let infos = estate.es_rteperminfos.filter(|_| at > 0)?;
    infos.nth(at - 1).as_rte_permission_info()
}
