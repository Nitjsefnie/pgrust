use super::CatalogArray;
use types_core::{INT2OID, OIDOID};

/// An int2 array of these dimensions behind its length word; `None`: a NULL element.
fn array(dims: &[i32], items: &[Option<i16>], bitmap: bool) -> CatalogArray {
    let words = |b: &mut Vec<u8>, w: &[i32]| b.extend(w.iter().flat_map(|w| w.to_ne_bytes()));
    let nulls = bitmap || items.contains(&None);
    let header = 16 + 8 * dims.len();
    let start = (header + items.len().div_ceil(8)).next_multiple_of(8);
    let mut b = Vec::new();
    words(
        &mut b,
        &[
            dims.len() as i32,
            if nulls { start as i32 } else { 0 },
            INT2OID as i32,
        ],
    );
    words(&mut b, dims);
    words(&mut b, &vec![1; dims.len()]);
    if nulls {
        b.resize(start - 4, 0);
        for (i, _) in items.iter().enumerate().filter(|(_, x)| x.is_some()) {
            b[header - 4 + i / 8] |= 1 << (i % 8);
        }
    }
    b.extend(items.iter().flatten().flat_map(|x| x.to_ne_bytes()));
    CatalogArray(b)
}

fn read(a: &CatalogArray) -> Result<Vec<i16>, String> {
    a.fixed()
        .map(|v| v.into_iter().map(i16::from_ne_bytes).collect())
        .map_err(|e| e.message().to_string())
}

#[test]
fn a_catalog_array_is_read_whatever_its_shape() {
    let plain = array(&[3], &[Some(1), Some(-2), Some(3)], false);
    assert!(plain.is_plain(INT2OID) && !plain.is_plain(OIDOID));
    assert_eq!(read(&plain), Ok(vec![1, -2, 3]));
    let square = array(&[2, 2], &[Some(1), Some(2), Some(3), Some(4)], false);
    assert!(!square.is_plain(INT2OID) && !square.is_vector());
    assert_eq!(read(&square), Ok(vec![1, 2, 3, 4]));
    let empty = array(&[], &[], false);
    assert!(!empty.is_plain(INT2OID));
    assert_eq!((empty.len(), read(&empty)), (0, Ok(vec![])));
    let all_set = array(&[2], &[Some(5), Some(6)], true);
    assert!(!all_set.is_plain(INT2OID));
    assert_eq!(read(&all_set), Ok(vec![5, 6]));
}

#[test]
fn a_null_in_a_catalog_array_is_an_error() {
    let a = array(&[3], &[Some(1), None, Some(3)], false);
    assert!(!a.is_plain(INT2OID));
    assert_eq!(
        read(&a),
        Err("null array element not allowed in this context".to_string())
    );
}
