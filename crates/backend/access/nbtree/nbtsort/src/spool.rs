//! A btree build's spool (BTSpool): the sort, and before it the entries held as `words`. They go to the sort as if they
//! had never been held when one has another form or there are more than the sort would hold in its memory.
use ::types_error::{PgError, PgResult};
use ::types_rel::Relation;
use ::types_tuple::itemptr::ItemPointerData;
use datum::Datum;
use nbtree::itup::{index_tuple_has_nulls, ITup};
use pgsync::{lock, Mutex};
use tuplesort::{SortCoordinate, Tuplesort, TUPLESORT_NONE};

use crate::words::{tid_bits, Code, Image, Merge, Words};

/// The sorted pieces of a parallel build's participants.
pub(crate) type Parts = Mutex<Vec<Vec<u128>>>;

/// # Safety
/// Good as long as `t` is.
unsafe fn bytes<'a>(t: ITup) -> &'a [u8] {
    core::slice::from_raw_parts(t, core::mem::size_of::<Image>())
}

pub(crate) struct Spool<'a, 'm> {
    heap: &'a Relation<'m>,
    index: &'a Relation<'m>,
    unique: bool,
    sort: Tuplesort,
    /// A parallel build's leader gets no entry itself, but `parts`.
    leader: bool,
    parts: Option<&'a Parts>,
    words: Option<Words>,
    merge: Option<Merge>,
    last: u128,
    out: Image,
    /// The sort's next entry, when it has any beside the words, and whether it was handed out.
    beside: Option<ITup>,
    taken: bool,
}

fn code(index: &Relation<'_>) -> PgResult<Option<Code>> {
    const DESC: i16 = 1;
    const NULLS_FIRST: i16 = 2;
    let n = index.indnkeyatts() as usize;
    if n > 4 || n != index.rd_att.natts as usize {
        return Ok(None);
    }
    let mut cols = [(tuplesort::SortComparator::Bool, false); 4];
    for (i, col) in cols[..n].iter_mut().enumerate() {
        let (family, ty, collation) = (
            index.rd_opfamily[i],
            index.rd_opcintype[i],
            index.rd_indcollation[i],
        );
        *col = (
            tuplesort::comparator_for_index_col(family, ty, collation)?,
            index.rd_indoption[i] & DESC != 0,
        );
    }
    Ok(Code::new(
        &cols[..n],
        index.rd_indoption[0] & NULLS_FIRST != 0,
    ))
}

impl<'a, 'm> Spool<'a, 'm> {
    pub(crate) fn begin(
        heap: &'a Relation<'m>,
        index: &'a Relation<'m>,
        unique: bool,
        nulls_not_distinct: bool,
        kib: i32,
        coordinate: Option<&SortCoordinate>,
        parts: Option<&'a Parts>,
    ) -> PgResult<Spool<'a, 'm>> {
        let begin = Tuplesort::begin_index_btree_coordinated;
        let sort = begin(
            heap,
            index,
            unique,
            nulls_not_distinct,
            kib,
            coordinate,
            TUPLESORT_NONE,
        )?;
        let code = if unique && nulls_not_distinct {
            None
        } else {
            code(index)?
        };
        Ok(Spool {
            heap,
            index,
            unique,
            sort,
            leader: coordinate.is_some_and(|c| !c.is_worker),
            parts,
            words: code.map(|c| Words::new(c, kib)),
            merge: None,
            last: u128::MAX,
            out: [0; 2],
            beside: None,
            taken: false,
        })
    }

    #[cold]
    fn give_up(&mut self) -> PgResult<()> {
        let sort = &mut self.sort;
        // SAFETY: an image outlives its call
        let put = &mut |t: &Image| sort.put_index_tuple_image(unsafe { bytes(t.as_ptr().cast()) });
        self.words.take().map_or(Ok(()), |w| w.hand_over(put))
    }

    pub(crate) fn put_index_tuple_image(&mut self, image: &[u8]) -> PgResult<()> {
        if let Some(w) = &mut self.words {
            if w.put_image(image)? {
                return Ok(());
            }
            self.give_up()?;
        }
        self.sort.put_index_tuple_image(image)
    }

    pub(crate) fn putindextuplevalues(
        &mut self,
        tid: ItemPointerData,
        values: &[Datum],
        isnull: &[bool],
    ) -> PgResult<()> {
        if let Some(w) = &mut self.words {
            let data = (!isnull[..w.code.n].contains(&true)).then(|| w.code.data(values));
            if w.put(tid_bits(&tid), data)? {
                return Ok(());
            }
            self.give_up()?;
        }
        self.sort.putindextuplevalues(tid, values, isnull)
    }

    /// A participant's end: its words to the leader; its sort ends too, for the leader waits for every one's run.
    pub(crate) fn finish_part(mut self) -> PgResult<()> {
        if let (Some(mut w), Some(parts)) = (self.words.take(), self.parts) {
            w.sort()?;
            let all = &mut *lock(parts);
            ::mcx::std_vec_reserve("index entries", all, w.pieces.len())?;
            all.append(&mut w.pieces);
        }
        self.sort.performsort()
    }

    pub(crate) fn performsort(&mut self) -> PgResult<()> {
        if let (Some(w), Some(parts)) = (&mut self.words, self.parts) {
            w.pieces = core::mem::take(&mut *lock(parts));
        }
        let words = self.words.take().filter(|w| !w.pieces.is_empty());
        if self.leader || words.is_none() {
            self.sort.performsort()?;
        }
        if let Some(mut w) = words {
            if self.leader {
                self.beside = self.sort.getindextuple(true)?;
            } else {
                w.sort()?;
            }
            self.merge = Some(Merge::new(w)?);
        }
        Ok(())
    }

    /// The next entry's tuple, good until the next call.
    pub(crate) fn getindextuple(&mut self) -> PgResult<Option<ITup>> {
        let Some(merge) = &mut self.merge else {
            return self.sort.getindextuple(true);
        };
        let word = merge.peek();
        if self.beside.is_some() {
            return self.next_of_both(word);
        }
        let Some(word) = word else { return Ok(None) };
        self.next_word(word).map(Some)
    }

    fn next_word(&mut self, word: u128) -> PgResult<ITup> {
        let merge = self.merge.as_mut().expect("words");
        let code = merge.words.code;
        if self.unique && code.same_key(self.last, word) {
            return Err(self.duplicate(code.image(self.last), code.image(word)));
        }
        merge.pop();
        self.last = word;
        self.out = code.image(word);
        Ok(self.out.as_ptr().cast())
    }

    /// `getindextuple` where some participants' entries went to the sort.
    #[cold]
    fn next_of_both(&mut self, word: Option<u128>) -> PgResult<Option<ITup>> {
        if core::mem::take(&mut self.taken) {
            self.beside = self.sort.getindextuple(true)?;
        }
        let Some(word) = word else {
            self.taken = true;
            return Ok(self.beside);
        };
        let Some(t) = self.beside else {
            return self.next_word(word).map(Some);
        };
        let image = self.merge.as_ref().expect("words").words.code.image(word);
        // SAFETY: both are live tuples of this index, and one without NULLs is an image
        let (order, other) = unsafe {
            let plain = |t: ITup| (!index_tuple_has_nulls(t)).then(|| t.cast::<Image>().read());
            let mine = image.as_ptr().cast();
            let other = plain(mine)
                .and(plain(t))
                .filter(|o| self.unique && o[1] == image[1]);
            (self.sort.compare_index_tuples(mine, t), other)
        };
        if let Some(other) = other {
            return Err(self.duplicate(image, other));
        }
        if order <= 0 {
            return self.next_word(word).map(Some);
        }
        self.taken = true;
        Ok(Some(t))
    }

    /// The sort's own error for two entries of one key. A serial build's sort gets every entry, so that of several such
    /// keys it names the one it would have met first.
    #[cold]
    fn duplicate(&mut self, a: Image, b: Image) -> Box<PgError> {
        let all = if self.leader { None } else { self.merge.take() };
        let again = || -> PgResult<()> {
            let kib = init_small::globals::maintenance_work_mem();
            let mut sort = Tuplesort::begin_index_btree_coordinated(
                self.heap,
                self.index,
                true,
                false,
                kib,
                None,
                TUPLESORT_NONE,
            )?;
            // SAFETY: an image outlives its call
            let put =
                &mut |t: &Image| sort.put_index_tuple_image(unsafe { bytes(t.as_ptr().cast()) });
            match all {
                Some(m) => m.words.hand_over(put)?,
                None => [a, b].iter().try_for_each(put)?,
            }
            sort.performsort()?;
            while sort.getindextuple(true)?.is_some() {}
            Ok(())
        };
        again()
            .err()
            .unwrap_or_else(|| Box::new(PgError::error("could not create unique index")))
    }

    /// # Safety
    /// Live tuples of this index.
    pub(crate) unsafe fn compare_index_tuples(&self, a: ITup, b: ITup) -> i32 {
        // SAFETY: the caller's
        unsafe { self.sort.compare_index_tuples(a, b) }
    }
}
