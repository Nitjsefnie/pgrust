use super::*;

/// PostgreSQL's output function hands on a cstring (an empty `"char"` cast to a bpchar is one zero byte).
#[test]
fn a_text_value_ends_at_its_first_zero_byte() {
    install();
    CONVERT.with(|c| c.set(false));
    TEXT_VARLENA.with(|c| c.set(true));
    let p = numeric_program(&[OutCol::new("t", TEXTOID, -1, -1, false)]);
    let mut node = WireNode::new();
    node.prepare(&p, None).unwrap();
    take_sent();
    let texts: [&[u8]; 7] = [
        b"\0",
        b"\0x",
        b"x\0",
        b"abcdefgh\0",
        b"abc\0efghijkl",
        b"\x01\x80\xff\x7f\x01\x80\xff\x7f",
        b"",
    ];
    for t in texts {
        let mut image = vec![((t.len() as u8 + 1) << 1) | 1];
        image.extend_from_slice(t);
        node.send_rows(&[image.as_ptr() as u64], &[0], 1).unwrap();
        let end = t.iter().position(|&b| b == 0).unwrap_or(t.len());
        assert_eq!(take_sent(), [datarow(&[Some(&t[..end])])], "{t:?}");
    }
    TEXT_VARLENA.with(|c| c.set(false));
}
