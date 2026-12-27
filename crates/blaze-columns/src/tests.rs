use alloc::{vec::Vec, string::String};

use crate::{Batch, Column, ColumnError, Field, Scalar, Texts, Type, Values};

fn texts(values: &[&str]) -> Texts {
    let mut out = Texts::new();
    for value in values {
        out.push(value);
    }
    out
}

#[test]
fn texts_are_offsets_into_one_string() {
    let t = texts(&["ab", "", "c"]);
    assert_eq!(t.offsets(), [0, 2, 2, 3]);
    assert_eq!(t.text(), "abc");
    assert!(t.iter().eq(["ab", "", "c"]));
}

#[test]
fn offsets_inside_a_character_are_refused() {
    let offsets = [0, 1, 2].to_vec();
    let err = Texts::from_parts(offsets, String::from("é")).unwrap_err();
    assert!(matches!(err, ColumnError::Offsets { .. }), "{err:?}");
}

#[test]
fn a_column_with_no_null_keeps_no_validity() {
    for ty in [Type::One(Scalar::U32), Type::List(Scalar::U32)] {
        assert_eq!(Column::nulls(ty, 0).unwrap().validity(), None);
    }
    let column = Column::options([Some(1u32), Some(2)]);
    assert_eq!(column.validity(), None);
    let column = Column::options([Some(1u32), None]);
    assert_eq!(column.validity(), Some(&[true, false][..]));
    assert_eq!((column.int(0), column.int(1), column.null_count()), (Some(1), None, 1));
}

#[test]
fn column_lengths_fail_before_allocating_unaddressable_buffers() {
    for ty in [Type::One(Scalar::Text), Type::List(Scalar::Text)] {
        assert!(matches!(Column::nulls(ty, usize::MAX), Err(ColumnError::Offsets { .. })));
        let column = Column::nulls(ty, 2).unwrap();
        assert_eq!((column.ty(), column.len(), column.null_count()), (ty, 2, 2));
    }
    let repeated = Column::repeat(7u64, 2);
    assert_eq!(repeated.int(1), Some(7));
}

#[test]
fn text_iterators_keep_empty_and_null_rows_distinct() {
    let plain = Column::texts_of(["é", ""]).unwrap();
    assert_eq!((plain.text(0), plain.text(1)), (Some("é"), Some("")));
    let optional = Column::opt_texts_of([Some(""), None]).unwrap();
    assert_eq!((optional.text(0), optional.text(1)), (Some(""), None));
}

#[test]
fn a_dictionary_key_past_its_values_is_refused() {
    let err = Column::dict([Some(0), Some(2)], texts(&["a", "b"])).unwrap_err();
    assert_eq!(err, ColumnError::DictKey { row: 1, key: 2, values: 2 });
    // A null row's key is not read.
    let column = Column::dict([Some(1), None], texts(&["a", "b"])).unwrap();
    assert_eq!((column.text(0), column.text(1)), (Some("b"), None));
}

#[test]
fn lists_are_offsets_into_their_elements() {
    let column = Column::list(
        [0, 2, 2, 3].to_vec(),
        Some([true, false, true].to_vec()),
        Values::U64([1, 2, 3].to_vec()),
    )
    .unwrap();
    assert_eq!(column.ty(), Type::List(Scalar::U64));
    let lists = column.lists().unwrap();
    assert_eq!((lists.slice::<u64>(0), lists.slice::<u64>(1), lists.slice::<u64>(2)), (Some(&[1, 2][..]), None, Some(&[3][..])));
    let bad = Column::list([0, 2, 1].to_vec(), None, Values::U64([1, 2].to_vec()));
    assert!(matches!(bad, Err(ColumnError::Offsets { .. })));
}

#[test]
fn a_batch_checks_its_columns_against_its_fields() {
    let fields = || {
        Vec::from_iter([Field::new("a", Type::One(Scalar::U32), false), Field::new("b", Type::One(Scalar::Text), true)])
    };
    let ok = Batch::try_new(
        fields(),
        Vec::from_iter([Column::values([1u32, 2]), Column::opt_texts(&[Some("x"), None])]),
    )
    .unwrap();
    assert_eq!((ok.num_rows(), ok.index_of("b")), (2, Some(1)));
    assert_eq!(ok.field(1).map(|field| field.name()), Some("b"));
    assert!(ok.field(2).is_none());
    let rows = Batch::try_new(
        fields(),
        Vec::from_iter([Column::values([1u32]), Column::opt_texts(&[Some("x"), None])]),
    );
    assert!(matches!(rows, Err(ColumnError::Rows { .. })), "{rows:?}");
    let null = Batch::try_new(
        fields(),
        Vec::from_iter([Column::options([Some(1u32), None]), Column::texts(&["x", "y"])]),
    );
    assert!(matches!(null, Err(ColumnError::Null { at: 0, row: 1 })), "{null:?}");
    let ty = Batch::try_new(
        fields(),
        Vec::from_iter([Column::values([1u64, 2]), Column::texts(&["x", "y"])]),
    );
    assert!(matches!(ty, Err(ColumnError::Type { at: 0, .. })), "{ty:?}");
}

#[test]
fn point_reads_preserve_nulls_empty_strings_and_dictionary_order() {
    let numbers = [Some(u64::MAX), None, Some(0)];
    let column = Column::options(numbers);
    let prim = column.u64s().unwrap();
    for (i, expected) in numbers.into_iter().enumerate() {
        assert_eq!(prim.get(i), expected);
    }

    let expected = [Some("é"), None, Some(""), Some("é")];
    let plain = Column::opt_texts(&expected);
    let keyed = Column::dict([Some(1), None, Some(0), Some(1)], texts(&["", "é"])).unwrap();
    for view in [plain.strs().unwrap(), keyed.strs().unwrap()] {
        for (i, value) in expected.iter().copied().enumerate() {
            assert_eq!(view.get(i), value);
        }
    }
    // Every key is a placeholder. Even key zero would be out of bounds.
    let nulls = Column::nulls(Type::One(Scalar::Dict), 1).unwrap();
    assert_eq!(nulls.strs().unwrap().get(0), None);
    assert_eq!(nulls.buffer().strs().unwrap().get(0), None);
    let raw = Values::Dict {
        keys: [u32::MAX, 0].to_vec(),
        values: texts(&["x"]),
    };
    assert!(raw.strs().unwrap().iter().eq([None, Some("x")]));
}

mod offsets {
    use alloc::vec::Vec;

    use crate::elias_fano::{decode, encode_u32_to, encode_u64_to};
    use crate::{EliasFanoError, EliasFanoView};

    fn check(bytes: &[u8], values: &[u64]) {
        let view = EliasFanoView::from_bytes(bytes).unwrap();
        assert_eq!(view.len(), values.len());
        assert_eq!(view.is_empty(), values.is_empty());
        assert_eq!(view.universe(), values.last().copied().unwrap_or(0));
        assert_eq!(view.checked_get(values.len()), None);
        assert_eq!(view.checked_get(usize::MAX), None);

        let mut decoded = Vec::new();
        let count = { decode(bytes, &mut decoded) }.unwrap();
        assert_eq!(count, values.len());
        assert_eq!(decoded.as_slice(), values);

        let probe = |x: u64| {
            let end = values.partition_point(|&v| v <= x);
            let expected = end.checked_sub(1).map(|i| (i, values[i]));
            assert_eq!(view.predecessor(x), expected, "probe {x}");
        };
        probe(0);
        probe(u64::MAX);
        for (i, &x) in values.iter().enumerate() {
            assert_eq!(view.get(i), x);
            assert_eq!(view.checked_get(i), Some(x));
            if i + 1 < values.len() {
                assert_eq!(view.get_pair(i), (x, values[i + 1]));
                probe(x + (values[i + 1] - x) / 2);
            }
            probe(x.saturating_sub(1));
            probe(x);
            probe(x.saturating_add(1));
        }
    }

    fn round_trip(values: &[u64]) {
        let mut out = Vec::new();
        // An unaligned section in a larger record, including the empty case.
        out.push(0xa5);
        let written = { encode_u64_to(values, &mut out) }.unwrap();
        assert_eq!(out[0], 0xa5);
        assert_eq!(out.len(), written + 1);
        check(&out[1..], values);
    }

    #[test]
    fn offsets_cover_width_extremes_duplicates_and_word_crossings() {
        round_trip(&[]);
        round_trip(&[0]);
        round_trip(&[u64::MAX]);
        round_trip(&[0; 513]);
        round_trip(&[17; 513]);
        round_trip(&[u64::MAX; 513]);
        round_trip(&[0, 0, 1, 1, 4, 4, 4, 5]);
        round_trip(&[1, u64::MAX - 2, u64::MAX - 1, u64::MAX]);
        let mut gap = [0; 513];
        gap[256..].fill(u64::MAX);
        round_trip(&gap);
        // Query zero rank 256 without taking the maximum shortcut. The
        // first 256 ones fill four words, then four empty words follow.
        gap[256..].fill(256);
        gap[512] = 257;
        round_trip(&gap);
        // Width one, with the last low bit exactly at a word boundary.
        let mut ones = [1u64; 64];
        ones[63] = 129;
        round_trip(&ones);
        let mut values = [0u64; 513];
        for n in [63usize, 64, 65, 255, 256, 257, 512, 513] {
            let rows = &mut values[..n];
            for (v, i) in rows.iter_mut().zip(0u64..) {
                *v = i;
            }
            round_trip(rows);
            for (v, i) in rows.iter_mut().zip(0u64..) {
                *v = (i / 3) * 117;
            }
            round_trip(rows);
            let stride = u64::MAX / u64::try_from(n).unwrap();
            for (v, i) in rows.iter_mut().zip(0u64..) {
                *v = i * stride;
            }
            round_trip(rows);
        }
    }

    #[test]
    fn u32_offsets_have_exact_wire_sizes_and_round_trip_as_u64() {
        let mut out = Vec::new();
        ({ encode_u32_to(&[0, u32::MAX, u32::MAX], &mut out) }).unwrap();
        check(&out, &[0, u64::from(u32::MAX), u64::from(u32::MAX)]);
        let mut values = Vec::new();
        let mut widened = Vec::new();
        // The inclusive maximum is (n - 1) * stride, just below n * stride.
        for (stride, width, size) in [(4u32, 1, 54_724), (8, 2, 67_220), (16, 3, 79_724)] {
            out.clear();
            values.clear();
            widened.clear();
            values.extend((0u32..100_000).map(|i| i * stride));
            widened.extend(values.iter().copied().map(u64::from));
            let written = { encode_u32_to(&values, &mut out) }.unwrap();
            assert_eq!(written, size);
            assert_eq!(out.len(), size);
            assert_eq!(EliasFanoView::from_bytes(&out).unwrap().low_bits(), width);
            assert!(written * 8 < values.len() * 7);
            assert!(written * 7 <= core::mem::size_of_val(values.as_slice()) * 2);
            check(&out, &widened);
        }
        // Mixed token lengths including empty spans, punctuation and long identifiers.
        let lengths = [1u32, 7, 3, 0, 2, 1, 29, 8, 12, 1, 2, 5];
        values.clear();
        widened.clear();
        let mut pos = 0u32;
        for i in 0..100_000 {
            values.push(pos);
            widened.push(u64::from(pos));
            pos += lengths[i % lengths.len()];
        }
        out.clear();
        let size = { encode_u32_to(&values, &mut out) }.unwrap();
        assert!(size * 7 <= core::mem::size_of_val(values.as_slice()) * 2);
        check(&out, &widened);
    }

    #[test]
    fn descending_offsets_are_refused_before_appending() {
        let mut out = Vec::new();
        let result = { encode_u32_to(&[1, 1, 0], &mut out) };
        assert!(matches!(result, Err(EliasFanoError::NotMonotone { index: 2, .. })));
        let result = { encode_u64_to(&[u64::MAX, 0], &mut out) };
        assert!(matches!(result, Err(EliasFanoError::NotMonotone { index: 1, .. })));
        assert!(out.is_empty());
    }
}
