use super::*;

fn parse(s: &str) -> Result<Vec<f32>, String> {
    let mut x = Box::new([0.0f32; VECTOR_MAX_DIM]);
    match parse_vector::<f32>(s.as_bytes(), -1, &mut x) {
        Ok(n) => Ok(x[..n].to_vec()),
        Err(e) => Err(e.message().to_string()),
    }
}

#[test]
fn parse_basics() {
    assert_eq!(parse("[1,2,3]").unwrap(), vec![1.0, 2.0, 3.0]);
    assert_eq!(parse("[1.,2.,3.]").unwrap(), vec![1.0, 2.0, 3.0]);
    assert_eq!(parse(" [ 1,  2 ,    3  ] ").unwrap(), vec![1.0, 2.0, 3.0]);
    assert_eq!(parse("[1e-46,1]").unwrap(), vec![0.0, 1.0]);
    assert_eq!(parse("[1.5e+38,-1.5e+38]").unwrap(), vec![1.5e38, -1.5e38]);
}

#[test]
fn parse_errors() {
    assert!(parse("[hello,1]")
        .err()
        .unwrap()
        .contains("invalid input syntax"));
    assert!(parse("[NaN,1]").err().unwrap().contains("NaN not allowed"));
    assert!(parse("[Infinity,1]")
        .err()
        .unwrap()
        .contains("infinite value not allowed"));
    assert!(parse("[4e38,1]")
        .err()
        .unwrap()
        .contains("\"4e38\" is out of range"));
    assert!(parse("[]").err().unwrap().contains("at least 1 dimension"));
    assert!(parse("[1,2,3")
        .err()
        .unwrap()
        .contains("invalid input syntax"));
    assert!(parse("[1,2,3]x")
        .err()
        .unwrap()
        .contains("invalid input syntax"));
    assert!(parse("1,2,3")
        .err()
        .unwrap()
        .contains("invalid input syntax"));
}

#[test]
fn from_payload_rejects_negative_and_oversized_dim() {
    // Negative stored dim (bytes FF FF = i16 -1). Before the fix this
    // sign-extended to ~2^64 and the wrapped length check let it through,
    // handing the unsafe kernels a bogus dim() for OOB reads.
    let mut buf = vec![0u8; VECTOR_PAYLOAD_HDR];
    buf[0] = 0xFF;
    buf[1] = 0xFF;
    let e = VecView::<f32>::from_payload(&buf).err().unwrap();
    assert!(e.message().contains("corrupt vector datum"));

    // Zero dim is also invalid (a valid vector has >= 1 dimension).
    let zero = vec![0u8; VECTOR_PAYLOAD_HDR];
    let e = VecView::<f32>::from_payload(&zero).err().unwrap();
    assert!(e.message().contains("corrupt vector datum"));

    // dim larger than VECTOR_MAX_DIM is rejected even with a large buffer.
    let big = (VECTOR_MAX_DIM as i16).wrapping_add(1);
    let mut buf = vec![0u8; VECTOR_PAYLOAD_HDR + (big as usize) * 4];
    buf[..2].copy_from_slice(&big.to_ne_bytes());
    let e = VecView::<f32>::from_payload(&buf).err().unwrap();
    assert!(e.message().contains("corrupt vector datum"));

    // A truncated payload whose header claims more elements than present.
    let mut buf = vec![0u8; VECTOR_PAYLOAD_HDR + 4]; // room for 1 element
    buf[..2].copy_from_slice(&3i16.to_ne_bytes()); // but claims 3
    let e = VecView::<f32>::from_payload(&buf).err().unwrap();
    assert!(e.message().contains("corrupt vector datum"));

    // A well-formed 2-element image is still accepted.
    let mut ok = vec![0u8; VECTOR_PAYLOAD_HDR + 2 * 4];
    ok[..2].copy_from_slice(&2i16.to_ne_bytes());
    let v = VecView::<f32>::from_payload(&ok).unwrap();
    assert_eq!(v.dim(), 2);
}

#[test]
fn cmp_matches_c() {
    let cx = mcx::MemoryContext::new_bump("t");
    let m = cx.mcx();
    let mk = |vals: &[f32]| {
        let mut b = VecBuilder::<f32>::new(m, vals.len()).unwrap();
        for (i, v) in vals.iter().enumerate() {
            b.set(i, *v);
        }
        b.image()
    };
    let a = mk(&[1.0, 2.0]);
    let b = mk(&[1.0, 2.0, 3.0]);
    let va = VecView::<f32>::from_payload(&a[4..]).unwrap();
    let vb = VecView::<f32>::from_payload(&b[4..]).unwrap();
    assert_eq!(vector_cmp_internal(&va, &vb), -1);
    assert_eq!(vector_cmp_internal(&vb, &va), 1);
    assert_eq!(vector_cmp_internal(&va, &va), 0);
}

#[test]
fn distance_kernels() {
    let cx = mcx::MemoryContext::new_bump("t");
    let m = cx.mcx();
    let mk = |vals: &[f32]| {
        let mut b = VecBuilder::<f32>::new(m, vals.len()).unwrap();
        for (i, v) in vals.iter().enumerate() {
            b.set(i, *v);
        }
        b.image()
    };
    let a = mk(&[0.0, 0.0]);
    let b = mk(&[3.0, 4.0]);
    let va = VecView::<f32>::from_payload(&a[4..]).unwrap();
    let vb = VecView::<f32>::from_payload(&b[4..]).unwrap();
    assert_eq!(l2_squared_distance(&va, &vb), 25.0);
    assert_eq!(inner_product(&va, &vb), 0.0);
    assert_eq!(l1_distance(&va, &vb), 7.0);
    assert_eq!(vector_norm(&vb), 5.0);
}

// Whole eights, a rest and both; small integers, which every order of summing adds exactly.
fn sums_over_lengths<E: Elem>() {
    let cx = mcx::MemoryContext::new("t");
    for n in [1usize, 7, 8, 9, 16, 37] {
        let value = |i: usize, k: i32| ((i as i32 * k) % 7 - 3) as f32;
        let mk = |k: i32| {
            let mut b = VecBuilder::<E>::new(cx.mcx(), n).unwrap();
            (0..n).for_each(|i| b.set(i, value(i, k)));
            b.image()
        };
        let (a, b) = (mk(3), mk(5));
        let (a, b) = (
            VecView::<E>::from_payload(&a[4..]).unwrap(),
            VecView::<E>::from_payload(&b[4..]).unwrap(),
        );
        let sum = |f: fn(f32, f32) -> f32| (0..n).map(|i| f(value(i, 3), value(i, 5))).sum::<f32>();
        assert_eq!(l2_squared_distance(&a, &b), sum(|x, y| (x - y) * (x - y)));
        assert_eq!(inner_product(&a, &b), sum(|x, y| x * y));
        assert_eq!(l1_distance(&a, &b), sum(|x, y| (x - y).abs()));
        let norms = sum(|x, _| x * x) as f64 * sum(|_, y| y * y) as f64;
        assert_eq!(
            cosine_similarity(&a, &b),
            sum(|x, y| x * y) as f64 / norms.sqrt()
        );
    }
}

#[test]
fn every_element_is_summed_once() {
    sums_over_lengths::<f32>();
    sums_over_lengths::<Half>();
}

#[test]
fn a_half_refuses_what_it_cannot_hold() {
    let mut x = [0.0f32; VECTOR_MAX_DIM];
    assert_eq!(
        parse_vector::<Half>(b"[65519,1e-8,0.1]", -1, &mut x).unwrap(),
        3
    );
    assert_eq!(x[..3], [65504.0, 0.0, 0.099975586]);
    let e = parse_vector::<Half>(b"[65520]", -1, &mut x).err().unwrap();
    assert_eq!(e.message(), "\"65520\" is out of range for type halfvec");
    let cx = mcx::MemoryContext::new("t");
    let mut b = VecBuilder::<Half>::new(cx.mcx(), 1).unwrap();
    assert_eq!(
        b.set_checked(0, -65520.0).err().unwrap().message(),
        "\"-65520\" is out of range for type halfvec"
    );
    assert!(b.set_checked(0, 65504.0).is_ok());
}

/// Upstream pgvector vector.c: vector_isspace includes '\v' (0x0b) and
/// elements are parsed with strtof, which skips C-locale isspace.
#[test]
fn vt_is_vector_whitespace() {
    assert!(vector_isspace(0x0b));
    assert!(vector_isspace(0x0c));
    assert!(!vector_isspace(0xa0));
    let (v, n) = strtof_prefix(b"\x0b1.5").unwrap();
    assert_eq!(n, 4);
    match v {
        StrtofVal::Ok(f) => assert_eq!(f, 1.5),
        _ => panic!("expected finite"),
    }
    // Non-ASCII Unicode space is not strtof whitespace.
    assert!(strtof_prefix(b"\xc2\xa01.5").is_none());
}
