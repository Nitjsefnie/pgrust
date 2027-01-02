//! The graph of a build written to the index, once it is complete or takes more than maintenance_work_mem.

use bufmgr::{LockBuffer, MarkBufferDirty, UnlockReleaseBuffer, BUFFER_LOCK_EXCLUSIVE};
use pgvector_hnsw::layout::*;
use pgvector_hnsw::utils::*;
use types_core::{Buffer, ForkNumber};
use types_error::{ErrorLocation, PgError, PgResult, ERRCODE_PROGRAM_LIMIT_EXCEEDED, NOTICE};
use types_hnsw::*;
use types_rel::Relation;
use types_storage::bufpage::PageRef;
use types_storage::storage::ReadBufferMode;

use crate::graph::{read, Element, Graph};

const MEMORY: &str = "pgvector_hnsw_build";

/// Where a graph goes, and the options it was built with.
pub struct Target<'a, 'mcx> {
    pub index: &'a Relation<'mcx>,
    pub fork: ForkNumber,
    pub dimensions: i32,
    pub m: i32,
    pub ef_construction: i32,
}

impl Target<'_, '_> {
    /// Flushes a graph that has filled its memory, unless another participant was first.
    pub fn flush_full(&self, graph: &mut Graph) -> PgResult<()> {
        if graph.flushed {
            return Ok(());
        }
        elog::ereport(NOTICE)
            .errmsg(format!(
                "hnsw graph no longer fits into maintenance_work_mem after {} tuples",
                graph.indtuples.get_mut()
            ))
            .errdetail("Building will take significantly more time.".to_string())
            .errhint("Increase maintenance_work_mem to speed up builds.".to_string())
            .finish(ErrorLocation::new(file!(), line!() as i32, "InsertTuple"))?;
        self.flush(graph)
    }

    /// FlushPages.
    pub fn flush(&self, graph: &mut Graph) -> PgResult<()> {
        self.create_meta_page()?;
        // C's list runs from the newest element to the oldest.
        let order: Vec<u32> = core::mem::take(&mut *pgsync::lock(&graph.head));
        self.create_graph_pages(graph, &order)?;
        self.write_neighbor_tuples(graph, &order)?;
        graph.clear();
        Ok(())
    }

    fn create_meta_page(&self) -> PgResult<()> {
        let buf = new_page(self.index, self.fork, HNSW_PAGE_ID)?;
        let meta = MetaPage {
            magic_number: HNSW_MAGIC_NUMBER,
            version: HNSW_VERSION,
            dimensions: self.dimensions as u32,
            m: self.m as u16,
            ef_construction: self.ef_construction as u16,
            entry_blkno: INVALID_BLOCK,
            entry_offno: INVALID_OFFSET,
            entry_level: -1,
            insert_page: INVALID_BLOCK,
        };
        let page = buf_page_bytes_mut(buf);
        meta.write(&mut page[PAGE_CONTENTS_OFF..PAGE_CONTENTS_OFF + METAPAGE_SIZE]);
        // pd_lower covers the metapage contents.
        buf_page_mut(buf).set_pd_lower((PAGE_CONTENTS_OFF + METAPAGE_SIZE) as u16);
        MarkBufferDirty(buf)?;
        UnlockReleaseBuffer(buf)
    }

    fn add(&self, buf: Buffer, item: &[u8], expected: u16) -> PgResult<()> {
        if buf_page_mut(buf).add_item(item, 0, 0) != Some(expected) {
            return Err(self.failed());
        }
        Ok(())
    }

    fn failed(&self) -> Box<PgError> {
        PgError::error(format!(
            "failed to add index item to \"{}\"",
            self.index.name()
        ))
        .into()
    }

    /// CreateGraphPages: the elements, with room for their neighbors.
    fn create_graph_pages(&self, graph: &mut Graph, order: &[u32]) -> PgResult<()> {
        let mut etup: Vec<u8> = Vec::new();
        let mut ntup_placeholder: Vec<u8> = Vec::new();
        let mut buf = new_page(self.index, self.fork, HNSW_PAGE_ID)?;
        for &i in order.iter().rev() {
            let e = graph.elem_mut(i);
            let etup_size = element_tuple_size(e.value.bytes().len());
            let ntup_size = neighbor_tuple_size(e.level, self.m);
            let combined_size = etup_size + ntup_size + SIZE_OF_ITEM_ID;
            if etup_size > HNSW_TUPLE_ALLOC_SIZE {
                return Err(PgError::error("index tuple too large")
                    .with_sqlstate(ERRCODE_PROGRAM_LIMIT_EXCEEDED)
                    .into());
            }

            let free = page_ref(buf).free_space();
            if free < etup_size || (combined_size <= HNSW_MAX_SIZE && free < combined_size) {
                build_append_page(self.index, &mut buf, self.fork, HNSW_PAGE_ID)?;
            }

            let blkno = bufmgr::BufferGetBlockNumber(buf);
            let offno = page_ref(buf).max_offset_number() + 1;
            e.at = (blkno, offno);
            e.neighbors_at = if combined_size <= HNSW_MAX_SIZE {
                (blkno, offno + 1)
            } else {
                (blkno + 1, 1)
            };
            serialize_element_tuple(&mut etup, e)?;
            self.add(buf, &etup, offno)?;

            if page_ref(buf).free_space() < ntup_size {
                build_append_page(self.index, &mut buf, self.fork, HNSW_PAGE_ID)?;
            }
            ntup_placeholder.clear();
            mcx::std_vec_resize(MEMORY, &mut ntup_placeholder, ntup_size, 0)?;
            ntup_placeholder[0] = HNSW_NEIGHBOR_TUPLE_TYPE;
            self.add(buf, &ntup_placeholder, e.neighbors_at.1)?;
        }

        let insert_page = bufmgr::BufferGetBlockNumber(buf);
        MarkBufferDirty(buf)?;
        UnlockReleaseBuffer(buf)?;

        let entry = graph.entry_point().map(|ep| {
            let e = graph.elem(ep);
            (e.at.0, e.at.1, e.level as i16)
        });
        update_meta_page(
            self.index,
            HNSW_UPDATE_ENTRY_ALWAYS,
            entry,
            insert_page,
            self.fork,
            true,
        )
    }

    /// WriteNeighborTuples: what the places were kept for, now that every element has its own.
    fn write_neighbor_tuples(&self, graph: &Graph, order: &[u32]) -> PgResult<()> {
        let mut ntup: Vec<u8> = Vec::new();
        for &i in order.iter().rev() {
            postgres_seams::check_for_interrupts::call()?;
            let e = graph.elem(i);
            self.serialize_neighbor_tuple(&mut ntup, graph, e)?;
            let (blkno, offno) = e.neighbors_at;
            let normal = ReadBufferMode::Normal;
            let buf = bufmgr::ReadBufferExtended(self.index, self.fork, blkno, normal, None)?;
            LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE)?;
            if !buf_page_mut(buf).index_tuple_overwrite(offno, &ntup) {
                return Err(self.failed());
            }
            MarkBufferDirty(buf)?;
            UnlockReleaseBuffer(buf)?;
        }
        Ok(())
    }

    fn serialize_neighbor_tuple(
        &self,
        buf: &mut Vec<u8>,
        graph: &Graph,
        e: &Element,
    ) -> PgResult<()> {
        buf.clear();
        mcx::std_vec_resize(MEMORY, buf, neighbor_tuple_size(e.level, self.m), 0)?;
        buf[0] = HNSW_NEIGHBOR_TUPLE_TYPE;
        buf[1] = ELEMENT_VERSION;
        let links = read(&e.links);
        let mut idx = 0usize;
        for lc in (0..=e.level as i32).rev() {
            let items = &links.layers[e.layer(lc)].items;
            for i in 0..hnsw_get_layer_m(self.m, lc) as usize {
                let (blkno, offno) = items.get(i).map_or((INVALID_BLOCK, INVALID_OFFSET), |n| {
                    graph.elem(n.element).at
                });
                let at = NEIGHBOR_TIDS_OFFSET + idx * 6;
                buf[at..at + 6].copy_from_slice(&itemptr_encode(blkno, offno));
                idx += 1;
            }
        }
        buf[2..4].copy_from_slice(&(idx as u16).to_ne_bytes());
        Ok(())
    }
}

/// The version every tuple of a new index has.
const ELEMENT_VERSION: u8 = 1;

fn serialize_element_tuple(buf: &mut Vec<u8>, e: &Element) -> PgResult<()> {
    let value = e.value.bytes();
    let links = read(&e.links);
    buf.clear();
    mcx::std_vec_resize(MEMORY, buf, element_tuple_size(value.len()), 0)?;
    buf[0] = HNSW_ELEMENT_TUPLE_TYPE;
    buf[1] = e.level;
    buf[2] = 0;
    buf[3] = ELEMENT_VERSION;
    for i in 0..HNSW_HEAPTIDS {
        let b = if i < links.heaptids_len as usize {
            ipd_to_bytes(&links.heaptids[i])
        } else {
            itemptr_encode(INVALID_BLOCK, INVALID_OFFSET)
        };
        buf[4 + i * 6..4 + i * 6 + 6].copy_from_slice(&b);
    }
    buf[4 + HNSW_HEAPTIDS * 6..4 + HNSW_HEAPTIDS * 6 + 6]
        .copy_from_slice(&itemptr_encode(e.neighbors_at.0, e.neighbors_at.1));
    buf[ELEMENT_DATA_OFFSET..ELEMENT_DATA_OFFSET + value.len()].copy_from_slice(value);
    Ok(())
}

fn page_ref<'a>(buf: Buffer) -> PageRef<'a> {
    // SAFETY: the build holds the exclusive lock of the page it fills.
    unsafe { PageRef::from_raw(bufmgr_seams::buffer_get_page::call(buf)) }
}
