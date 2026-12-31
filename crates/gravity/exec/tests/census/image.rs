use gravity_exec::inputs::front::Front;

/// # Safety
/// `p`: a live varlena image.
pub(super) unsafe fn payload(p: *mut u8) -> Option<(*mut u8, usize)> {
    let b0 = *p;
    if b0 & 0x01 == 0x01 {
        let len = ((b0 >> 1) & 0x7F) as usize;
        (b0 != 0x01 && len > 1).then(|| (p.add(1), len - 1))
    } else if b0 & 0x03 == 0 {
        let len = (u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]) >> 2) as usize;
        (len > 4).then(|| (p.add(4), len - 4))
    } else {
        None
    }
}

/// Another literal equals `p`'s.
pub(super) fn twin(f: &Front<'_>, p: u32) -> bool {
    // SAFETY: the plan's own images.
    let image = |q: usize| {
        f.nodes[q]
            .as_const()
            .filter(|k| k.constlen == -1 && !k.constisnull)
            .and_then(|k| unsafe {
                payload(k.constvalue.as_usize() as *mut u8)
                    .map(|(b, n)| core::slice::from_raw_parts(b, n))
            })
    };
    let p = p as usize;
    (0..f.nodes.len()).any(|q| q != p && image(q).is_some() && image(q) == image(p))
}
