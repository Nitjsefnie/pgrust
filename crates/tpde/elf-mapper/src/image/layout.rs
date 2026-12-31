// SPDX-FileCopyrightText: 2025 Contributors to TPDE <https://tpde.org>
// SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception

//! Where an image's sections lie and which pages they share.

use super::*;

impl MapperImage<'_> {
    pub fn layout(&mut self, assembler: &mut AssemblerElf<'_>, page: usize) -> PgResult<usize> {
        self.layout_joined(assembler, page, false)
    }
    /// `layout`; with `join`, the read-only sections lie behind the code in its pages and share its window: a small
    /// image takes one page instead of two.
    pub(crate) fn layout_joined(
        &mut self,
        assembler: &mut AssemblerElf<'_>,
        page: usize,
        join: bool,
    ) -> PgResult<usize> {
        self.reset();
        ensure(usize::BITS == 64, "ELF mapper requires 64-bit addresses")?;
        ensure(page.is_power_of_two(), "invalid mapping page size")?;
        let arch = match assembler.target().elf_machine {
            EM_AARCH64 => Architecture::Aarch64,
            EM_X86_64 => Architecture::X86_64,
            _ => return Err(invalid("unsupported ELF architecture")),
        };
        // Create the terminator-bearing section before collecting the allocation roster.
        let eh_frame = assembler.get_default_section(SectionKind::EHFrame)?;
        let frame = assembler.get_section(eh_frame)?;
        ensure(
            frame.flags & SHF_ALLOC != 0 && frame.kind != SHT_NOBITS && !frame.is_virtual,
            "EH frame requires allocated initialized storage",
        )?;
        let s = &mut *self.state;
        s.architecture = arch;
        s.page = page;
        s.eh_frame = eh_frame;
        s.local_count = assembler.local_symbol_count();
        let count = s
            .local_count
            .checked_add(assembler.global_symbols().len())
            .ok_or_else(|| invalid("symbol count overflow"))?;
        s.addresses.resize(count, 0)?;
        s.slots.resize(count, 0)?;
        for sec in assembler.data_sections() {
            if sec.flags & SHF_ALLOC == 0 {
                continue;
            }
            let key = u32::from(sec.flags & SHF_EXECINSTR == 0) * 4
                + u32::from(sec.flags & SHF_WRITE != 0) * 2
                + u32::from(sec.kind == SHT_NOBITS);
            s.sections.push(Section {
                reference: sec.get_ref(),
                key,
            })?;
        }
        s.sections
            .sort_unstable_by_key(|v| (v.key, v.reference.id()));
        let mut offset = count
            .checked_mul(16)
            .ok_or_else(|| invalid("PLT size overflow"))?;
        s.code_end = offset;
        let mut previous = 0;
        if count != 0 {
            previous = SHF_ALLOC | SHF_EXECINSTR;
            s.permissions.push(Permission {
                offset: 0,
                flags: previous,
            })?;
        }
        for entry in &*s.sections {
            let sec = assembler.get_section_mut(entry.reference)?;
            ensure(sec.align.is_power_of_two(), "invalid section alignment")?;
            let joins = join
                && previous & (SHF_EXECINSTR | SHF_WRITE) == SHF_EXECINSTR
                && sec.flags & SHF_WRITE == 0;
            if previous != sec.flags && !joins {
                offset = align_up(offset, page)?;
                s.permissions.push(Permission {
                    offset,
                    flags: sec.flags,
                })?;
                previous = sec.flags;
            } else {
                offset = align_up(offset, sec.align as usize)?;
            }
            sec.addr = offset as u64;
            let mut size =
                usize::try_from(sec.size()).map_err(|_| invalid("section size overflow"))?;
            if entry.reference == eh_frame {
                size = size
                    .checked_add(4)
                    .ok_or_else(|| invalid("EH frame size overflow"))?;
            }
            offset = offset
                .checked_add(size)
                .ok_or_else(|| invalid("mapped image size overflow"))?;
            ensure(
                offset <= isize::MAX as usize,
                "mapped image exceeds pointer range",
            )?;
            if sec.flags & SHF_EXECINSTR != 0 {
                s.code_end = offset;
            }
        }
        s.permissions.push(Permission { offset, flags: 0 })?;
        s.size = offset;
        Ok(offset)
    }
}
