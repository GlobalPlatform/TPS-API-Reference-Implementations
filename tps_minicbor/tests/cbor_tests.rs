/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
mod support;

use support::{Sample, decode_all};
use tps_minicbor::{
    Decode, DecodeError, Decoder, EncodeError, EncodeItem, Encoder, Item, Major, Sizer, encode,
    encoded_len,
};

#[test]
fn encode_decode_u64() {
    let value = 42u64;
    let mut buf = [0u8; 32];
    let len = encode(&value, &mut buf).expect("encode");
    let decoded = decode_all::<u64>(&buf[..len]).expect("decode");
    assert_eq!(decoded, value);
}

#[test]
fn encode_decode_negative_i64() {
    let value = -24i64;
    let mut buf = [0u8; 32];
    let len = encode(&value, &mut buf).expect("encode");
    let decoded = decode_all::<i64>(&buf[..len]).expect("decode");
    assert_eq!(decoded, value);
}

#[test]
fn encode_decode_i64_min() {
    let mut buf = [0u8; 16];
    let len = encode(&i64::MIN, &mut buf).expect("encode i64::MIN");
    let decoded = decode_all::<i64>(&buf[..len]).expect("decode i64::MIN");
    assert_eq!(decoded, i64::MIN);
}

#[test]
fn encode_decode_text_and_bytes() {
    let text = "cbor";
    let data: &[u8] = b"\x01\x02\x03";
    let mut buf = [0u8; 64];
    let mut s = Sizer::new();
    s.array_len(2).expect("array len");
    text.size(&mut s).expect("text size");
    data.size(&mut s).expect("bytes size");
    let total = s.len();
    let mut e = Encoder::<4>::new(&mut buf);
    let mut array = e.array_with_len(2).expect("array");
    array.insert_ref(text).expect("text");
    array.insert_ref(data).expect("bytes");
    array.end().expect("end array");
    assert_eq!(e.len(), total);

    let encoded_len = e.len();
    let mut d = Decoder::new(&buf[..encoded_len]);
    let len = d.array_len().expect("array len");
    assert_eq!(len, 2);
    let decoded_text = <&str>::decode(&mut d).expect("text");
    let decoded_data = <&[u8]>::decode(&mut d).expect("bytes");
    assert_eq!(decoded_text, text);
    assert_eq!(decoded_data, data);
    assert_eq!(d.pos(), encoded_len);
}

#[test]
fn encode_decode_sample() {
    let sample = Sample {
        id: 7,
        name: "node",
        data: b"\x10\x20",
    };
    let mut buf = [0u8; 64];
    let len = encode(&sample, &mut buf).expect("encode");
    let decoded = decode_all::<Sample>(&buf[..len]).expect("decode");
    assert_eq!(decoded.id, sample.id);
    assert_eq!(decoded.name, sample.name);
    assert_eq!(decoded.data, sample.data);
}

#[test]
fn decode_rejects_trailing_bytes() {
    let value = 1u64;
    let mut buf = [0u8; 16];
    let len = encode(&value, &mut buf).expect("encode");
    buf[len] = 0xff;
    let res = decode_all::<u64>(&buf[..len + 1]);
    assert!(res.is_err());
}

#[test]
fn encode_u64_boundaries() {
    fn assert_enc(value: u64, expected: &[u8]) {
        let mut buf = [0u8; 16];
        let len = encode(&value, &mut buf).expect("encode");
        assert_eq!(&buf[..len], expected);
    }

    assert_enc(23, &[0x17]);
    assert_enc(24, &[0x18, 0x18]);
    assert_enc(255, &[0x18, 0xff]);
    assert_enc(256, &[0x19, 0x01, 0x00]);
    assert_enc(65_535, &[0x19, 0xff, 0xff]);
    assert_enc(65_536, &[0x1a, 0x00, 0x01, 0x00, 0x00]);
    assert_enc(4_294_967_295, &[0x1a, 0xff, 0xff, 0xff, 0xff]);
    assert_enc(
        4_294_967_296,
        &[0x1b, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00],
    );
}

#[test]
fn encode_i64_negative_boundaries() {
    fn assert_enc(value: i64, expected: &[u8]) {
        let mut buf = [0u8; 16];
        let len = encode(&value, &mut buf).expect("encode");
        assert_eq!(&buf[..len], expected);
    }

    assert_enc(-1, &[0x20]);
    assert_enc(-24, &[0x37]);
    assert_enc(-25, &[0x38, 0x18]);
    assert_enc(-256, &[0x38, 0xff]);
    assert_enc(-257, &[0x39, 0x01, 0x00]);
    assert_enc(-65_536, &[0x39, 0xff, 0xff]);
    assert_enc(-65_537, &[0x3a, 0x00, 0x01, 0x00, 0x00]);
    // i64::MIN = -9223372036854775808; CBOR encodes as 0x3b + 8 bytes of 0x7fffffffffffffff
    assert_enc(
        i64::MIN,
        &[0x3b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
    );
}

#[test]
fn encode_length_headers_for_text_and_bytes() {
    fn assert_enc<T: EncodeItem>(value: T, expected: &[u8]) {
        let mut buf = [0u8; 80];
        let len = encode(&value, &mut buf).expect("encode");
        assert_eq!(&buf[..len], expected);
    }

    let short_bytes = [0x01, 0x02, 0x03];
    assert_enc(&short_bytes[..], &[0x43, 0x01, 0x02, 0x03]);
    let long_bytes = [0u8; 24];
    let mut expected = [0u8; 26];
    expected[0] = 0x58;
    expected[1] = 24;
    assert_enc(&long_bytes[..], &expected);

    assert_enc("hi", &[0x62, b'h', b'i']);
    let long_text = "abcdefghijklmnopqrstuvwx";
    let mut expected_text = [0u8; 26];
    expected_text[0] = 0x78;
    expected_text[1] = 24;
    expected_text[2..].copy_from_slice(long_text.as_bytes());
    assert_enc(long_text, &expected_text);
}

#[test]
fn decode_u64_header_widths() {
    let inputs: &[(&[u8], u64)] = &[
        (&[0x17], 23),
        (&[0x18, 0x18], 24),
        (&[0x18, 0xff], 255),
        (&[0x19, 0x01, 0x00], 256),
        (&[0x19, 0xff, 0xff], 65_535),
        (&[0x1a, 0x00, 0x01, 0x00, 0x00], 65_536),
        (&[0x1a, 0xff, 0xff, 0xff, 0xff], 4_294_967_295),
        (
            &[0x1b, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00],
            4_294_967_296,
        ),
    ];

    for (bytes, expected) in inputs {
        let value = decode_all::<u64>(bytes).expect("decode");
        assert_eq!(value, *expected);
    }
}

#[test]
fn decode_rejects_indefinite_length() {
    let data = [0x5f];
    let res = decode_all::<&[u8]>(&data);
    assert!(matches!(res, Err(DecodeError::IndefiniteLength)));
}

#[test]
fn encode_nested_array_builder() {
    let mut buf = [0u8; 64];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let mut array = encoder.array().expect("start array");
    array.insert(32u8).expect("first item");
    let mut nested = array.array().expect("start nested");
    nested.insert("foo").expect("nested text");
    nested.insert(128u16).expect("nested int");
    nested.end().expect("end nested");
    array.insert(&[1u8, 2, 3, 4][..]).expect("bytes");
    array.end().expect("end array");

    let expected = [
        0x83, 0x18, 0x20, 0x82, 0x63, 0x66, 0x6f, 0x6f, 0x18, 0x80, 0x44, 0x01, 0x02, 0x03, 0x04,
    ];
    assert_eq!(encoder.encoded(), expected);
}

#[test]
fn encode_map_builder() {
    let mut buf = [0u8; 64];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let mut map = encoder.map().expect("start map");
    map.insert_key_value("a", 1u8).expect("kv a");
    map.insert_key_value("b", "c").expect("kv b");
    map.end().expect("end map");

    let expected = [0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x61, 0x63];
    assert_eq!(encoder.encoded(), expected);
}

#[test]
fn encode_map_builder_bstr_key() {
    let mut buf = [0u8; 64];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let mut map = encoder.map().expect("start map");
    map.insert_key_value(&b"k"[..], 1u8).expect("kv k");
    map.end().expect("end map");

    let expected = [0xa1, 0x41, 0x6b, 0x01];
    assert_eq!(encoder.encoded(), expected);
}

#[test]
fn encode_map_builder_mixed_key_types() {
    let mut buf = [0u8; 64];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let mut map = encoder.map().expect("start map");
    map.insert_key_value(1u8, "one").expect("kv int");
    map.insert_key_value("two", 2u8).expect("kv tstr");
    map.insert_key_value(&b"three"[..], 3u8).expect("kv bstr");
    map.end().expect("end map");

    let expected = [
        0xa3, 0x01, 0x63, 0x6f, 0x6e, 0x65, 0x63, 0x74, 0x77, 0x6f, 0x02, 0x45, 0x74, 0x68, 0x72,
        0x65, 0x65, 0x03,
    ];
    assert_eq!(encoder.encoded(), expected);
}

#[test]
fn encode_map_builder_empty_bstr_key() {
    let mut buf = [0u8; 64];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let mut map = encoder.map().expect("start map");
    map.insert_key_value(&b""[..], 1u8).expect("kv empty bstr");
    map.end().expect("end map");

    let expected = [0xa1, 0x40, 0x01];
    assert_eq!(encoder.encoded(), expected);
}

#[test]
fn decode_map_iter_bstr_key() {
    // {h'6b': 1} — map(1), bstr(1) "k", uint 1
    let data = [0xa1, 0x41, 0x6b, 0x01];
    let mut dec = Decoder::new(&data);
    let item = dec.decode().expect("decode");
    match item {
        Item::Map(map) => {
            let pairs: Vec<(&[u8], u64)> = map
                .iter()
                .map(|res| {
                    let (k, v) = res.expect("pair");
                    let k = match k {
                        Item::Bytes(b) => b,
                        other => panic!("unexpected key {other:?}"),
                    };
                    let v = match v {
                        Item::Unsigned(v) => v,
                        other => panic!("unexpected val {other:?}"),
                    };
                    (k, v)
                })
                .collect();
            assert_eq!(pairs, vec![(&b"k"[..], 1)]);
        }
        other => panic!("unexpected item {other:?}"),
    }
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_map_builder_deterministic_order() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut encoder = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = encoder.map().expect("start map");
    map.insert_key_value("b", 2u8).expect("kv b");
    map.insert_key_value("aa", 3u8).expect("kv aa");
    map.insert_key_value("a", 1u8).expect("kv a");
    map.end().expect("end map");

    let expected = [
        0xa3, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02, 0x62, 0x61, 0x61, 0x03,
    ];
    assert_eq!(encoder.encoded(), expected);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_map_builder_deterministic_order_with_len() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut encoder = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = encoder.map_with_len(3).expect("start map");
    map.insert_key_value("b", 2u8).expect("kv b");
    map.insert_key_value("aa", 3u8).expect("kv aa");
    map.insert_key_value("a", 1u8).expect("kv a");
    map.end().expect("end map");

    let expected = [
        0xa3, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02, 0x62, 0x61, 0x61, 0x03,
    ];
    assert_eq!(encoder.encoded(), expected);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_map_builder_deterministic_order_bstr_keys() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut encoder = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = encoder.map().expect("start map");
    map.insert_key_value(&b"b"[..], 2u8).expect("kv b");
    map.insert_key_value(&b"aa"[..], 3u8).expect("kv aa");
    map.insert_key_value(&b"a"[..], 1u8).expect("kv a");
    map.end().expect("end map");

    // Pure bytewise-lex compares raw encoded bytes directly (no length-first
    // tie-break): b"a"(0x41 0x61) < b"b"(0x41 0x62) < b"aa"(0x42 0x61 0x61),
    // since the header byte 0x41 < 0x42 regardless of what follows.
    let expected = [
        0xa3, 0x41, 0x61, 0x01, 0x41, 0x62, 0x02, 0x42, 0x61, 0x61, 0x03,
    ];
    assert_eq!(encoder.encoded(), expected);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_map_builder_deterministic_order_int_bstr_tstr_collision() {
    // Keys "a" (tstr), 1 (uint), and b"a" (bstr) all encode to a single byte,
    // so ordering among equal-length keys must fall back to bytewise-lex
    // comparison of the *encoded* bytes: 0x01 (uint 1) < 0x41 0x61 (bstr "a")
    // < 0x61 0x61 (tstr "a").
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut encoder = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = encoder.map().expect("start map");
    map.insert_key_value("a", 1u8).expect("kv tstr a");
    map.insert_key_value(1u8, 2u8).expect("kv int 1");
    map.insert_key_value(&b"a"[..], 3u8).expect("kv bstr a");
    map.end().expect("end map");

    let expected = [0xa3, 0x01, 0x02, 0x41, 0x61, 0x03, 0x61, 0x61, 0x01];
    assert_eq!(encoder.encoded(), expected);
}

#[test]
fn decode_item_array_iter() {
    let data = [0x83, 0x01, 0x02, 0x03];
    let mut dec = Decoder::new(&data);
    let item = dec.decode().expect("decode");
    match item {
        Item::Array(arr) => {
            let values: Vec<u64> = arr
                .iter()
                .map(|res| match res.expect("item") {
                    Item::Unsigned(v) => v,
                    other => panic!("unexpected item {other:?}"),
                })
                .collect();
            assert_eq!(values, vec![1, 2, 3]);
        }
        other => panic!("unexpected item {other:?}"),
    }
}

#[test]
fn decode_item_map_iter() {
    let data = [0xa2, 0x01, 0x02, 0x03, 0x04];
    let mut dec = Decoder::new(&data);
    let item = dec.decode().expect("decode");
    match item {
        Item::Map(map) => {
            let pairs: Vec<(u64, u64)> = map
                .iter()
                .map(|res| {
                    let (k, v) = res.expect("pair");
                    let k = match k {
                        Item::Unsigned(v) => v,
                        other => panic!("unexpected key {other:?}"),
                    };
                    let v = match v {
                        Item::Unsigned(v) => v,
                        other => panic!("unexpected val {other:?}"),
                    };
                    (k, v)
                })
                .collect();
            assert_eq!(pairs, vec![(1, 2), (3, 4)]);
        }
        other => panic!("unexpected item {other:?}"),
    }
}

#[test]
fn decode_item_tag() {
    let data = [0xc1, 0x01];
    let mut dec = Decoder::new(&data);
    let item = dec.decode().expect("decode");
    match item {
        Item::Tag(tagged) => {
            assert_eq!(tagged.tag, 1);
            let inner = tagged.item().expect("tag item");
            assert!(matches!(inner, Item::Unsigned(1)));
        }
        other => panic!("unexpected item {other:?}"),
    }
}

#[test]
fn decode_item_simple_undefined() {
    let data = [0xf0, 0xf7];
    let mut dec = Decoder::new(&data);
    let first = dec.next().expect("first");
    assert!(matches!(first, Item::Simple(16)));
    let second = dec.next().expect("second");
    assert!(matches!(second, Item::Undefined));
}

#[test]
fn decode_all_rejects_trailing_bytes_item() {
    let data = [0x01, 0x02];
    let mut dec = Decoder::new(&data);
    let res = dec.decode();
    assert!(matches!(res, Err(DecodeError::TrailingBytes)));
}

#[test]
fn encode_with_custom_max_depth() {
    let mut buf = [0u8; 64];
    let mut encoder = Encoder::<6>::new(&mut buf);
    let mut outer = encoder.array().expect("start array");
    let inner = outer.array().expect("start nested");
    inner.end().expect("end nested");
    outer.end().expect("end array");
    assert_eq!(encoder.encoded(), [0x81, 0x80]);
}

#[test]
fn encode_with_custom_max_depth_rejects_too_deep() {
    let mut buf = [0u8; 32];
    let mut encoder = Encoder::<1>::new(&mut buf);
    let mut array = encoder.array().expect("start array");
    let res = array.array();
    assert!(matches!(res, Err(EncodeError::NestingTooDeep)));
    array.end().expect("end array");
    assert_eq!(encoder.encoded(), [0x80]);
}

#[cfg(feature = "float")]
#[test]
fn encode_float_canonical_nan() {
    let mut buf = [0u8; 16];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let val = half::f16::from_bits(0x7e01);
    encoder.insert(val).expect("encode f16");
    assert_eq!(encoder.encoded(), &[0xf9, 0x7e, 0x00]);

    let mut encoder = Encoder::<4>::new(&mut buf);
    let val = f32::from_bits(0x7fc0_0001);
    encoder.insert(val).expect("encode f32");
    assert_eq!(encoder.encoded(), &[0xf9, 0x7e, 0x00]);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_map_free_fn() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];

    // Build a value that contains a map with out-of-order keys using
    // the free encode_deterministic function and verify the keys are sorted.
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = enc.map().expect("map");
    map.insert_key_value("b", 2u8).expect("b");
    map.insert_key_value("aa", 3u8).expect("aa");
    map.insert_key_value("a", 1u8).expect("a");
    map.end().expect("end");

    // RFC 8949 bytewise-lex sorted: "a"(1 byte) < "b"(1 byte, lex) < "aa"(2 bytes)
    let expected = [
        0xa3, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02, 0x62, 0x61, 0x61, 0x03,
    ];
    assert_eq!(enc.encoded(), expected);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_nested_map() {
    // Verify that nested maps are also sorted.
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut outer = enc.map().expect("outer map");
    let mut inner = outer.key(1u8).expect("key 1").map().expect("inner map");
    inner.insert_key_value("b", 2u8).expect("b");
    inner.insert_key_value("a", 1u8).expect("a");
    inner.end().expect("end inner");
    outer.end().expect("end outer");

    // outer map: {1: {"a": 1, "b": 2}} — inner map keys sorted
    let expected = [
        0xa1, 0x01, // map(1), key=1
        0xa2, // map(2)
        0x61, 0x61, 0x01, // "a": 1
        0x61, 0x62, 0x02, // "b": 2
    ];
    assert_eq!(enc.encoded(), expected);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_nested_map_bstr_keys() {
    // Verify that nested maps with bstr keys are also sorted.
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut outer = enc.map().expect("outer map");
    let mut inner = outer.key(1u8).expect("key 1").map().expect("inner map");
    inner.insert_key_value(&b"b"[..], 2u8).expect("b");
    inner.insert_key_value(&b"a"[..], 1u8).expect("a");
    inner.end().expect("end inner");
    outer.end().expect("end outer");

    // outer map: {1: {h'61': 1, h'62': 2}} — inner map keys sorted
    let expected = [
        0xa1, 0x01, // map(1), key=1
        0xa2, // map(2)
        0x41, 0x61, 0x01, // h'61': 1
        0x41, 0x62, 0x02, // h'62': 2
    ];
    assert_eq!(enc.encoded(), expected);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_rejects_duplicate_keys() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = enc.map().expect("map");
    map.insert_key_value("a", 1u8).expect("first a");
    map.insert_key_value("a", 2u8).expect("second a inserted");
    let result = map.end();
    assert!(matches!(result, Err(EncodeError::DuplicateKey)));
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_rejects_duplicate_bstr_keys() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = enc.map().expect("map");
    map.insert_key_value(&b"a"[..], 1u8).expect("first a");
    map.insert_key_value(&b"a"[..], 2u8)
        .expect("second a inserted");
    let result = map.end();
    assert!(matches!(result, Err(EncodeError::DuplicateKey)));
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_rejects_duplicate_integer_keys() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = enc.map().expect("map");
    map.insert_key_value(1u8, "first").expect("first 1");
    map.insert_key_value(1u8, "second")
        .expect("second 1 inserted");
    let result = map.end();
    assert!(matches!(result, Err(EncodeError::DuplicateKey)));
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn new_deterministic_rejects_undersized_scratch() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 32];
    let result = Encoder::<4>::new_deterministic(&mut buf, &mut scratch);
    assert!(matches!(result, Err(EncodeError::OutOfSpace(64))));
}

#[test]
fn new_with_overflow_rescues_header_shrink() {
    // Header reservation (9 bytes) plus 3 one-byte items pushes the logical position to 12,
    // beyond the 10-byte buffer. Once the array header shrinks to 1 byte (count == 3), the
    // logical position drops back to 4, which fits. With overflow_scratch supplied, the real
    // byte values pushed past `buf` are preserved so the shrink can recover them correctly.
    let mut buf = [0u8; 10];
    let mut overflow = [0u8; 8];
    let mut encoder = Encoder::<4>::new_with_overflow(&mut buf, &mut overflow);
    let mut array = encoder.array().expect("start array");
    array.insert(1u8).expect("first item");
    array.insert(2u8).expect("second item");
    array.insert(3u8).expect("third item");
    array.end().expect("rescued end array");
    assert_eq!(encoder.encoded(), [0x83, 0x01, 0x02, 0x03]);
}

#[test]
fn new_without_overflow_cannot_rescue_header_shrink() {
    // Same shape as `new_with_overflow_rescues_header_shrink`, but without a scratch buffer to
    // preserve the real byte values pushed past `buf`. The eventual shrink would bring the
    // logical position back to a value that fits, but the lost bytes make the rescue unsound,
    // so this must still fail — with the exact number of bytes the complete encode requires.
    let mut buf = [0u8; 10];
    let mut encoder = Encoder::<4>::new(&mut buf);
    let mut array = encoder.array().expect("start array");
    array.insert(1u8).expect("first item");
    array.insert(2u8).expect("second item");
    array.insert(3u8).expect("third item");
    let result = array.end();
    assert!(matches!(result, Err(EncodeError::OutOfSpace(4))));
}

#[test]
fn encode_map_rejects_duplicate_keys_always() {
    // Duplicate detection must fire even without deterministic_encoding feature.
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map().expect("map");
    map.insert_key_value(1u8, "first").expect("first");
    map.insert_key_value(1u8, "second")
        .expect("second inserted");
    let result = map.end();
    assert!(matches!(result, Err(EncodeError::DuplicateKey)));
}

#[test]
fn encode_map_rejects_duplicate_bstr_keys_always() {
    // Duplicate detection for bstr keys must fire even without
    // deterministic_encoding feature.
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map().expect("map");
    map.insert_key_value(&b"a"[..], "first").expect("first");
    map.insert_key_value(&b"a"[..], "second")
        .expect("second inserted");
    let result = map.end();
    assert!(matches!(result, Err(EncodeError::DuplicateKey)));
}

#[cfg(feature = "float")]
#[test]
fn decode_f64_round_trip() {
    use tps_minicbor::encode;
    let value = 1.5f64;
    let mut buf = [0u8; 16];
    let len = encode(&value, &mut buf).expect("encode");
    let decoded = decode_all::<f64>(&buf[..len]).expect("decode");
    assert_eq!(decoded, value);
}

#[cfg(feature = "float")]
#[test]
fn decode_f32_round_trip() {
    use tps_minicbor::encode;
    let value = 1.5f32;
    let mut buf = [0u8; 16];
    let len = encode(&value, &mut buf).expect("encode");
    let decoded = decode_all::<f32>(&buf[..len]).expect("decode");
    assert_eq!(decoded, value);
}

#[test]
fn encode_tag_builder() {
    let mut buf = [0u8; 32];
    let mut encoder = Encoder::<4>::new(&mut buf);
    encoder.tag(1).expect("tag").item(1u8).expect("tag item");
    assert_eq!(encoder.encoded(), [0xc1, 0x01]);
}

// ── RFC 8949 §3.3 / Appendix F: reserved simple-value encodings ────────────────
//
// `Simple::new` is the only public constructor for the `Simple` wrapper type,
// and it must reject the entire reserved range 20-31 (20-23 are the dedicated
// false/true/null/undefined values; 24-31 are reserved two-byte encodings that
// RFC 8949 Appendix F explicitly calls out as not well-formed, e.g. `f8 18`,
// `f8 1f`). The crate-internal `Encoder::simple` helper also rejects the full
// 20..=31 range directly in its own match arms (Stage 1b Finding 7 fix), so
// this invariant holds independent of the `Simple::new` guard.
#[test]
fn simple_new_rejects_entire_reserved_range() {
    for v in 20u8..=31 {
        assert!(
            matches!(tps_minicbor::Simple::new(v), Err(EncodeError::InvalidValue)),
            "Simple::new({v}) should be rejected (RFC 8949 Appendix F reserved range)"
        );
    }
    // Boundary check: values just outside the reserved range are accepted.
    assert!(tps_minicbor::Simple::new(19).is_ok());
    assert!(tps_minicbor::Simple::new(32).is_ok());
}

// ── RFC 8949 Appendix F, Subkind 2: reserved two-byte simple-value encodings ───
//
// RFC 8949 §3.3: "An encoder MUST NOT issue two-byte sequences that start
// with 0xf8 ... and continue with a byte less than 0x20 (32 decimal). Such
// sequences are not well-formed." Appendix F's example list of non-well-formed
// inputs is explicit: "f8 00, f8 01, f8 18, f8 1f" — i.e. the *entire* 0..=31
// range, not just the false/true/null/undefined sub-range 20..=23.
//
// Stage 1b fix: `Decoder::next`/`Decoder::skip_item` now reject the whole
// 0..=31 range for the two-byte simple-value form, per Stage 1 finding
// "decoder accepts non-well-formed 0xf8 0x00..0x13 two-byte simple values".
#[test]
fn decode_rejects_non_well_formed_two_byte_simple_values_0_to_19() {
    for v in 0u8..=19 {
        let data = [0xf8, v];
        let mut dec = Decoder::new(&data);
        let result = dec.next();
        assert!(
            matches!(result, Err(DecodeError::InvalidAdditionalInfo)),
            "0xf8 {v:#04x} should be rejected as non-well-formed, got {result:?}"
        );
    }
}

#[test]
fn decode_rejects_reserved_two_byte_simple_values_20_to_31() {
    for v in 20u8..=31 {
        let data = [0xf8, v];
        let mut dec = Decoder::new(&data);
        let result = dec.next();
        assert!(
            matches!(result, Err(DecodeError::InvalidAdditionalInfo)),
            "0xf8 {v:#04x} should be rejected as non-well-formed, got {result:?}"
        );
    }
    // Values >= 32 in the two-byte form are well-formed (unassigned simple values).
    let data = [0xf8, 32];
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Ok(Item::Simple(32))));
    let data = [0xf8, 255];
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Ok(Item::Simple(255))));
}

// ── RFC 8949 Appendix F, Subkind 1: reserved additional-information values ─────
//
// Additional info values 28, 29, and 30 are reserved for all major types and
// must always be rejected, independent of which major type they're paired
// with (major type 0 unsigned, 1 negative, 2 bytes, 3 text, 4 array, 5 map,
// 7 simple/float all use the same header-parsing logic).
#[test]
fn decode_rejects_reserved_additional_info_across_major_types() {
    for major in [0u8, 1, 2, 3, 4, 5, 7] {
        for addl in [28u8, 29, 30] {
            let first_byte = (major << 5) | addl;
            let data = [first_byte];
            let mut dec = Decoder::new(&data);
            let result = dec.next();
            assert!(
                matches!(result, Err(DecodeError::InvalidAdditionalInfo)),
                "major type {major} with reserved additional info {addl} ({first_byte:#04x}) \
                 should be rejected, got {result:?}"
            );
        }
    }
}

// ── RFC 8949 §4.2.1: preferred float serialization must select the shortest
// width that round-trips exactly, including for subnormal values ─────────────
#[cfg(feature = "float")]
#[test]
fn encode_decode_f64_subnormal_round_trip() {
    use tps_minicbor::encode;
    // Smallest positive subnormal f64 (not representable exactly in f16 or
    // f32, so must be encoded as a full 8-byte float).
    let value = f64::from_bits(1);
    let mut buf = [0u8; 16];
    let len = encode(&value, &mut buf).expect("encode");
    assert_eq!(
        buf[0], 0xfb,
        "subnormal f64 should use the 8-byte float form"
    );
    let decoded = decode_all::<f64>(&buf[..len]).expect("decode");
    assert_eq!(decoded.to_bits(), value.to_bits());
}

#[cfg(feature = "float")]
#[test]
fn encode_f16_smallest_subnormal_round_trip() {
    // Smallest positive subnormal in half-precision: bit pattern 0x0001.
    // RFC 8949 §4.2.1's shortest-form rule means this value, which is
    // exactly representable in f16, must be encoded in the 3-byte f16 form.
    use tps_minicbor::encode;
    let value = half::f16::from_bits(1).to_f64();
    let mut buf = [0u8; 16];
    let len = encode(&value, &mut buf).expect("encode");
    assert_eq!(&buf[..len], &[0xf9, 0x00, 0x01]);
    let decoded = decode_all::<f64>(&buf[..len]).expect("decode");
    assert_eq!(decoded.to_bits(), value.to_bits());
}

// ── RFC 8949 §4.2.3: length-first map key ordering (RFC 7049-compatible) ───────
//
// `deterministic_encoding` implements the *length-first* ordering of §4.2.3,
// not the pure bytewise-lexicographic "core deterministic encoding
// requirements" ordering of §4.2.1. This is disclosed in the crate's top
// level documentation. This test pins the behaviour using the RFC's own
// §4.2.3 example key set {10, -1, false, 100, "z"}, whose correctly
// length-first-sorted order (10, -1, false, 100, "z") differs from the pure
// bytewise-lex order given in §4.2.1 (10, 100, -1, "z", "aa") for an
// overlapping example set. Here all five keys are one byte when encoded
// except 100 (0x1864, two bytes), so length-first vs. pure bytewise-lex
// agree on relative order except that both orderings happen to agree for
// this particular key set on final placement of the two-byte key last;
// what this test actually pins down is that 1-byte keys are sorted purely
// by encoded-byte value (0x0a < 0x20 < 0xf4) before the 2-byte key (0x1864).
// ── RFC 8949 §4.2.1: pure bytewise-lexicographic map key ordering ─────────────
//
// Per human ruling on Stage 1 Finding 4, `deterministic_encoding` implements
// the pure bytewise-lexicographic "core deterministic encoding requirements"
// ordering of §4.2.1, not the alternative length-first ordering of §4.2.3.
// This test uses the RFC's own key set {10, -1, false, 100, "z"} (from the
// §4.2.3 length-first example) and pins the pure bytewise-lex order instead:
// comparing raw encoded bytes byte-by-byte gives 10 (0x0a) < 100 (0x18 0x64)
// < -1 (0x20) < "z" (0x61 0x7a) < false (0xf4), since the first byte alone
// (0x0a < 0x18 < 0x20 < 0x61 < 0xf4) already orders every key here.
#[cfg(feature = "deterministic_encoding")]
#[test]
fn encode_deterministic_bytewise_lex_ordering_rfc_example() {
    let mut buf = [0u8; 64];
    let mut scratch = [0u8; 64];
    let mut encoder = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).unwrap();
    let mut map = encoder.map().expect("start map");
    // Insert out of order.
    map.insert_key_value(100u8, "hundred").expect("100");
    map.insert_key_value("z", "letter").expect("z");
    map.insert_key_value(false, "bool").expect("false");
    map.insert_key_value(-1i8, "neg one").expect("-1");
    map.insert_key_value(10u8, "ten").expect("10");
    map.end().expect("end map");

    // Expected pure bytewise-lex order: 10 (0x0a), 100 (0x1864), -1 (0x20),
    // "z" (0x617a), false (0xf4).
    let mut dec = Decoder::new(encoder.encoded());
    let map = dec.next().expect("decode map");
    let Item::Map(map) = map else {
        panic!("expected map");
    };
    let keys: std::vec::Vec<_> = map.iter().map(|pair| pair.expect("pair").0).collect();
    assert!(matches!(keys[0], Item::Unsigned(10)));
    assert!(matches!(keys[1], Item::Unsigned(100)));
    assert!(matches!(keys[2], Item::Negative(-1)));
    assert!(matches!(keys[3], Item::Text("z")));
    assert!(matches!(keys[4], Item::Bool(false)));
}

// ── `skip_item` also rejects the non-well-formed 0xf8 0x00..0x13 range ────────
//
// `Decoder::skip_item` (used e.g. when an array/map element is skipped while
// locating a later element, or while computing an array's span) shares the
// same `(0..=31)` range check as `next()`, fixed in Stage 1b. This test
// exercises that code path by embedding the non-well-formed sequence as the
// first element of a two-element array: `next()` bounds the array eagerly via
// `skip_items`/`skip_item`, so decoding the array itself now fails.
#[test]
fn skip_item_rejects_non_well_formed_two_byte_simple_value() {
    // Array [simple(0) as f8 00, 1] = 0x82 0xf8 0x00 0x01
    let data = [0x82, 0xf8, 0x00, 0x01];
    let mut dec = Decoder::new(&data);
    let result = dec.next();
    assert!(matches!(result, Err(DecodeError::InvalidAdditionalInfo)));
}

// ── Stage 3: a byte/text string header lying about its length must not
// overflow `pos + len` and must not be reinterpreted as an in-bounds length ──
//
// A CBOR byte/text string header can declare any 64-bit length. Before the
// Stage 3 fix, `self.pos + len > self.buf.len()` computed with a plain `+`
// could itself overflow (panicking on debug builds) or wrap around to a
// small value (silently treating the lying header as if it were a short,
// in-bounds string on release builds, returning unrelated buffer bytes as
// the "decoded" value instead of rejecting the input).

#[test]
fn decode_bytes_header_with_max_u64_length_returns_error() {
    // Byte string (major 2), 8-byte length field = u64::MAX.
    let data = [0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::UnexpectedEof)));

    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.bytes(), Err(DecodeError::UnexpectedEof)));
}

#[test]
fn decode_text_header_with_max_u64_length_returns_error() {
    // Text string (major 3), 8-byte length field = u64::MAX.
    let data = [0x7b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::UnexpectedEof)));

    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.text(), Err(DecodeError::UnexpectedEof)));
}

#[test]
fn decode_nested_bytes_inside_array_with_max_u64_length_returns_error() {
    // Array of 1 element, whose element is a byte string with an 8-byte
    // length field of u64::MAX. Exercises `skip_bytes` via `skip_item`,
    // which `next()` uses to bound the array's span.
    let mut data = std::vec![0x81u8, 0x5b];
    data.extend_from_slice(&[0xff; 8]);
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::UnexpectedEof)));
}

#[test]
fn decode_crafted_length_that_wraps_to_in_bounds_offset_is_rejected() {
    // Byte string header whose 8-byte length, added to `pos` (9, the header
    // size), wraps back around to a small in-bounds value if computed with
    // plain unchecked `usize` addition. Must still be rejected outright,
    // never accepted as a short in-bounds string.
    let pos_after_header = 9u64;
    let len = 0u64.wrapping_sub(pos_after_header).wrapping_add(6);
    let mut data = std::vec![0x5bu8];
    data.extend_from_slice(&len.to_be_bytes());
    data.extend_from_slice(&[0xaa; 11]);
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::UnexpectedEof)));
}

// ── Stage 3: unbounded array/map/tag nesting must not overflow the stack ──
//
// `next()`'s `MAJOR_ARRAY`/`MAJOR_MAP`/`MAJOR_TAG` arms eagerly walk the full
// nested structure via `skip_items`/`skip_item` before ever returning to the
// caller. Before the Stage 3 fix this recursion had no depth limit, so a
// few-hundred-byte payload of deeply nested containers could exhaust the
// call stack. `MAX_DECODE_DEPTH` bounds this recursion, returning
// `DecodeError::NestingTooDeep` once exceeded.

#[test]
fn decode_deeply_nested_tags_returns_nesting_too_deep() {
    // 1000 nested tag headers (tag 0 = 0xc0), terminated by an unsigned 0.
    let mut data = std::vec![0xc0u8; 1000];
    data.push(0x00);
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::NestingTooDeep)));
}

#[test]
fn decode_deeply_nested_arrays_returns_nesting_too_deep() {
    // 1000 nested single-element arrays (0x81), terminated by an unsigned 0.
    let mut data = std::vec![0x81u8; 1000];
    data.push(0x00);
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::NestingTooDeep)));
}

#[test]
fn decode_deeply_nested_maps_returns_nesting_too_deep() {
    // 1000 nested single-entry maps (0xa1) whose value is the next map,
    // terminated by a key/value pair of unsigned integers.
    let mut data = std::vec![0xa1u8; 1000];
    data.push(0x00);
    data.push(0x00);
    let mut dec = Decoder::new(&data);
    assert!(matches!(dec.next(), Err(DecodeError::NestingTooDeep)));
}

#[test]
fn decode_moderately_nested_tags_within_limit_succeeds() {
    // Well within MAX_DECODE_DEPTH: nesting this shallow must keep working.
    let mut data = std::vec![0xc0u8; 10];
    data.push(0x00);
    let mut dec = Decoder::new(&data);
    assert!(dec.next().is_ok());
}

/***************************************************************************************************
 * Pass-through re-encoding of the decoder's view types
 **************************************************************************************************/
// The decoder's `Item`, `Array`, `Map` and `TaggedItem` can be handed straight
// back to an encoder, which is what a generated codec needs for anything its
// schema does not model. A non-deterministic encoder copies the borrowed bytes,
// so the round trip is byte exact.

// Decode one item from `input` and re-encode it, returning the bytes written.
fn passthrough(input: &[u8]) -> Vec<u8> {
    let mut dec = Decoder::new(input);
    let item = dec.decode().expect("decode");
    let mut buf = std::vec![0u8; input.len() + 16];
    let len = encode(&item, &mut buf).expect("re-encode");
    buf.truncate(len);
    buf
}

#[test]
fn passthrough_scalars_round_trip_byte_exactly() {
    for input in [
        &[0x01u8][..],                 // 1
        &[0x20][..],                   // -1
        &[0x43, 0x01, 0x02, 0x03][..], // h'010203'
        &[0x63, 0x66, 0x6f, 0x6f][..], // "foo"
        &[0xf4][..],                   // false
        &[0xf5][..],                   // true
        &[0xf6][..],                   // null
        &[0xf7][..],                   // undefined
        &[0xf0][..],                   // simple(16)
        &[0xf8, 0xff][..],             // simple(255)
    ] {
        assert_eq!(passthrough(input), input, "round trip of {input:02x?}");
    }
}

#[test]
fn passthrough_array_round_trips_byte_exactly() {
    // [1, [2, 3], "x"]
    let input = [0x83, 0x01, 0x82, 0x02, 0x03, 0x61, 0x78];
    assert_eq!(passthrough(&input), input);
}

#[test]
fn passthrough_map_round_trips_byte_exactly() {
    // {1: "a", "b": [2]} -- already in canonical key order.
    let input = [0xa2, 0x01, 0x61, 0x61, 0x61, 0x62, 0x81, 0x02];
    assert_eq!(passthrough(&input), input);
}

#[test]
fn passthrough_tag_round_trips_byte_exactly() {
    // 1(1363896240), the RFC 8949 epoch-time example.
    let input = [0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0];
    assert_eq!(passthrough(&input), input);
}

#[test]
fn passthrough_nested_container_round_trips_byte_exactly() {
    // {"a": 24({"b": [1, 2]})} -- a map inside a tag inside a map.
    let input = [
        0xa1, 0x61, 0x61, 0xd8, 0x18, 0xa1, 0x61, 0x62, 0x82, 0x01, 0x02,
    ];
    assert_eq!(passthrough(&input), input);
}

#[test]
fn passthrough_size_is_exact_when_copying() {
    // On the copying path the sizing pass must agree exactly with the encode,
    // so that a two-pass caller allocates neither too little nor too much.
    let input = [0x83, 0x01, 0x82, 0x02, 0x03, 0x61, 0x78];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    assert_eq!(encoded_len(&item).expect("size"), input.len());
}

#[test]
fn passthrough_views_encode_directly() {
    // The view types implement EncodeItem themselves, not only via Item.
    let array = [0x82, 0x01, 0x02];
    let mut dec = Decoder::new(&array);
    let Item::Array(view) = dec.decode().expect("decode") else {
        panic!("expected an array");
    };
    let mut buf = [0u8; 8];
    let len = encode(&view, &mut buf).expect("encode");
    assert_eq!(&buf[..len], &array);

    let map = [0xa1, 0x01, 0x02];
    let mut dec = Decoder::new(&map);
    let Item::Map(view) = dec.decode().expect("decode") else {
        panic!("expected a map");
    };
    let len = encode(&view, &mut buf).expect("encode");
    assert_eq!(&buf[..len], &map);

    let tagged = [0xc1, 0x01];
    let mut dec = Decoder::new(&tagged);
    let Item::Tag(view) = dec.decode().expect("decode") else {
        panic!("expected a tag");
    };
    let len = encode(&view, &mut buf).expect("encode");
    assert_eq!(&buf[..len], &tagged);
}

#[test]
fn passthrough_copies_non_preferred_headers_verbatim() {
    // 0x1801 is 1 written in a two-byte header: accepted on decode, and the
    // copying path reproduces it rather than normalising it.
    let input = [0x81, 0x18, 0x01];
    assert_eq!(passthrough(&input), input);
}

#[test]
fn passthrough_rejects_invalid_utf8_in_a_skipped_text_string() {
    // 0x80 is not valid UTF-8. Skipping the array's contents on decode does not
    // check the text string, so the defect only surfaces when the subtree is
    // walked again to be re-encoded.
    let input = [0x81, 0x61, 0x80];
    let mut dec = Decoder::new(&input);
    let Item::Array(view) = dec.decode().expect("decode") else {
        panic!("expected an array");
    };
    // The copying path never looks inside, so it succeeds.
    let mut buf = [0u8; 8];
    assert!(encode(&view, &mut buf).is_ok());
    // Walking it does look inside, and reports what was wrong.
    let err = view
        .iter()
        .next()
        .expect("one item")
        .expect_err("invalid utf-8");
    assert_eq!(err, DecodeError::InvalidUtf8);
}

/***************************************************************************************************
 * Pass-through re-encoding under a deterministic encoder
 **************************************************************************************************/
// A deterministic encoder cannot copy a subtree's bytes, because map entries are
// sorted when the map is closed and a copied map is never opened by this
// encoder. It re-encodes structurally instead, so sorting reaches every nesting
// level including inside a passed-through subtree.

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_sorts_a_top_level_map() {
    // {"b": 2, "a": 1} decoded, then re-encoded deterministically.
    let input = [0xa2, 0x61, 0x62, 0x02, 0x61, 0x61, 0x01];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let len = tps_minicbor::encode_deterministic(&item, &mut buf, &mut scratch).expect("re-encode");
    assert_eq!(&buf[..len], &[0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02]);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_sorts_a_nested_map() {
    // {"k": {"b": 2, "a": 1}}: the inner map is reached only by walking the
    // outer one, which is the case a byte copy would miss.
    let input = [0xa1, 0x61, 0x6b, 0xa2, 0x61, 0x62, 0x02, 0x61, 0x61, 0x01];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let len = tps_minicbor::encode_deterministic(&item, &mut buf, &mut scratch).expect("re-encode");
    assert_eq!(
        &buf[..len],
        &[0xa1, 0x61, 0x6b, 0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02]
    );
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_sorts_a_map_inside_an_array_inside_a_tag() {
    // 24([{"b": 2, "a": 1}]): sorting has to reach through two container levels
    // and a tag.
    let input = [0xd8, 0x18, 0x81, 0xa2, 0x61, 0x62, 0x02, 0x61, 0x61, 0x01];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let len = tps_minicbor::encode_deterministic(&item, &mut buf, &mut scratch).expect("re-encode");
    assert_eq!(
        &buf[..len],
        &[0xd8, 0x18, 0x81, 0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02]
    );
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_rejects_duplicate_keys_the_decoder_accepted() {
    // RFC 8949 section 5.6 makes duplicate map keys invalid, but this decoder
    // does not check for them, so {"a": 1, "a": 2} decodes. Re-encoding it
    // deterministically does check, and refuses.
    let input = [0xa2, 0x61, 0x61, 0x01, 0x61, 0x61, 0x02];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    assert_eq!(
        tps_minicbor::encode_deterministic(&item, &mut buf, &mut scratch),
        Err(EncodeError::DuplicateKey)
    );
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_normalises_non_preferred_headers() {
    // [0x18, 0x01] is 1 in a two-byte header. A deterministic encoder must emit
    // preferred serialization, so the output is shorter than the input and
    // shorter than the size pass predicted. That is permitted; only an
    // under-count would not be.
    let input = [0x81, 0x18, 0x01];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let planned = encoded_len(&item).expect("size");
    assert_eq!(planned, input.len());
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let len = tps_minicbor::encode_deterministic(&item, &mut buf, &mut scratch).expect("re-encode");
    assert_eq!(&buf[..len], &[0x81, 0x01]);
    assert!(len < planned);
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_reports_malformed_borrowed_bytes() {
    // Invalid UTF-8 inside a text string the original decode only skipped over.
    // The deterministic path walks the subtree, so it finds it.
    let input = [0x81, 0x61, 0x80];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    assert_eq!(
        tps_minicbor::encode_deterministic(&item, &mut buf, &mut scratch),
        Err(EncodeError::MalformedItem(DecodeError::InvalidUtf8))
    );
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn deterministic_passthrough_fails_cleanly_when_too_deeply_nested() {
    // Structural re-encoding recurses, bounded by the encoder's frame stack:
    // a subtree deeper than the encoder's nesting depth reports NestingTooDeep
    // rather than exhausting the call stack.
    let input = [0x81, 0x81, 0x81, 0x81, 0x81, 0x81, 0x00];
    let mut dec = Decoder::new(&input);
    let item = dec.decode().expect("decode");
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let mut enc = Encoder::<2>::new_deterministic(&mut buf, &mut scratch).expect("encoder");
    assert_eq!(enc.insert(item).err(), Some(EncodeError::NestingTooDeep));
}

/***************************************************************************************************
 * The presorted map fast path
 *
 * Zero-cost determinism: when every key is known when the code is written, the
 * caller emits them in canonical order and the library only has to check. These
 * tests pin that the check is real, that it needs no scratch buffer, and that it
 * has none of the limits of the duplicate-key scan it replaces.
 **************************************************************************************************/

#[test]
fn presorted_map_accepts_canonical_order_without_scratch() {
    // A plain encoder: no scratch buffer exists, so no sort is possible. One
    // comparison per adjacent pair is the entire cost.
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_presorted().expect("open");
    map.insert_key_value("a", 1u8).expect("a");
    map.insert_key_value("b", 2u8).expect("b");
    map.insert_key_value("c", 3u8).expect("c");
    map.end().expect("end");
    assert_eq!(
        enc.encoded(),
        &[0xa3, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02, 0x61, 0x63, 0x03]
    );
}

#[test]
fn presorted_map_rejects_keys_out_of_order() {
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_presorted().expect("open");
    map.insert_key_value("b", 1u8).expect("b");
    map.insert_key_value("a", 2u8).expect("a");
    assert_eq!(map.end(), Err(EncodeError::KeysNotSorted));
}

#[test]
fn presorted_map_rejects_duplicate_keys() {
    // Canonical order is strict, so the same comparison that finds disorder
    // finds duplicates.
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_presorted().expect("open");
    map.insert_key_value("a", 1u8).expect("first");
    map.insert_key_value("a", 2u8).expect("second");
    assert_eq!(map.end(), Err(EncodeError::DuplicateKey));
}

#[test]
fn presorted_map_with_len_still_checks_the_pair_count() {
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_with_len_presorted(2).expect("open");
    map.insert_key_value("a", 1u8).expect("a");
    assert_eq!(map.end(), Err(EncodeError::InvalidValue));
}

#[test]
fn presorted_map_orders_by_encoded_bytes_not_by_text() {
    // RFC 8949 section 4.2.1 compares the encoded key bytes, so the header byte
    // leads: "z" (0x61 0x7a) precedes "aa" (0x62 0x61 0x61) even though text
    // order is the other way round. A generator sorting its literal keys has to
    // sort the encodings, not the strings.
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_presorted().expect("open");
    map.insert_key_value("z", 1u8).expect("z");
    map.insert_key_value("aa", 2u8).expect("aa");
    map.end().expect("end");
    assert_eq!(
        enc.encoded(),
        &[0xa2, 0x61, 0x7a, 0x01, 0x62, 0x61, 0x61, 0x02]
    );
}

#[test]
fn presorted_map_rejects_text_order_that_is_not_canonical_order() {
    let mut buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_presorted().expect("open");
    map.insert_key_value("aa", 1u8).expect("aa");
    map.insert_key_value("z", 2u8).expect("z");
    assert_eq!(map.end(), Err(EncodeError::KeysNotSorted));
}

#[test]
fn presorted_map_accepts_a_map_larger_than_the_duplicate_key_cap() {
    // Integer keys 0..=64: the one-byte encodings 0x00..=0x17 precede the
    // two-byte 0x18 0x18..=0x18 0x40, so numeric order is canonical order here.
    let mut buf = [0u8; 256];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_with_len_presorted(65).expect("open");
    for key in 0u8..65 {
        map.insert_key_value(key, 0u8).expect("pair");
    }
    map.end().expect("end");
    assert_eq!(enc.encoded().len(), 2 + 24 * 2 + 41 * 3);
    assert_eq!(&enc.encoded()[..4], &[0xb8, 0x41, 0x00, 0x00]);
}

#[test]
fn presorted_map_checks_past_the_duplicate_key_cap() {
    // `check_duplicate_keys` is quadratic and gives up above 64 entries. The
    // linear order check has no such cap, so a duplicate in the 65th pair is
    // still caught.
    let mut buf = [0u8; 256];
    let mut enc = Encoder::<4>::new(&mut buf);
    let mut map = enc.map_presorted().expect("open");
    for key in 0u8..64 {
        map.insert_key_value(key, 0u8).expect("pair");
    }
    map.insert_key_value(63u8, 0u8).expect("duplicate pair");
    assert_eq!(map.end(), Err(EncodeError::DuplicateKey));
}

/// A stand-in for a generated codec for a map with literal keys: it receives an
/// `Encoder` rather than a builder, which is how generated code reaches the
/// presorted entry point at any nesting depth.
struct PresortedInner;

impl EncodeItem for PresortedInner {
    fn size(&self, s: &mut Sizer) -> Result<(), EncodeError> {
        s.map_len(2)?;
        s.text("a")?;
        s.uint(1)?;
        s.text("b")?;
        s.uint(2)
    }

    fn encode<const N: usize>(&self, e: &mut Encoder<'_, N>) -> Result<(), EncodeError> {
        let mut map = e.map_with_len_presorted(2)?;
        map.insert_key_value("a", 1u8)?;
        map.insert_key_value("b", 2u8)?;
        map.end()
    }
}

#[test]
fn presorted_map_is_reachable_at_depth_through_encode_item() {
    let mut buf = [0u8; 32];
    let len = encode(&PresortedInner, &mut buf).expect("encode");
    assert_eq!(len, encoded_len(&PresortedInner).expect("size"));

    let mut nested = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut nested);
    let mut arr = enc.array_with_len(1).expect("array");
    arr.insert(PresortedInner).expect("inner");
    arr.end().expect("end");
    assert_eq!(
        enc.encoded(),
        &[0x81, 0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x02]
    );
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn presorted_map_verifies_rather_than_sorts_on_a_deterministic_encoder() {
    // The presorted path is a promise from the caller, so it is checked even
    // when a sort buffer is available: a generator bug surfaces as an error
    // instead of being silently repaired.
    let mut buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let mut enc = Encoder::<4>::new_deterministic(&mut buf, &mut scratch).expect("encoder");
    let mut map = enc.map_presorted().expect("open");
    map.insert_key_value("b", 1u8).expect("b");
    map.insert_key_value("a", 2u8).expect("a");
    assert_eq!(map.end(), Err(EncodeError::KeysNotSorted));
}

#[cfg(feature = "deterministic_encoding")]
#[test]
fn presorted_and_sorted_maps_agree_on_canonical_input() {
    let mut presorted_buf = [0u8; 32];
    let mut enc = Encoder::<4>::new(&mut presorted_buf);
    let mut map = enc.map_with_len_presorted(2).expect("open");
    map.insert_key_value(1u8, "x").expect("1");
    map.insert_key_value("a", "y").expect("a");
    map.end().expect("end");
    let presorted_len = enc.encoded().len();

    let mut sorted_buf = [0u8; 32];
    let mut scratch = [0u8; 32];
    let mut enc = Encoder::<4>::new_deterministic(&mut sorted_buf, &mut scratch).expect("encoder");
    let mut map = enc.map_with_len(2).expect("open");
    // Deliberately the wrong way round, for the sort to fix.
    map.insert_key_value("a", "y").expect("a");
    map.insert_key_value(1u8, "x").expect("1");
    map.end().expect("end");
    let sorted_len = enc.encoded().len();

    assert_eq!(presorted_len, sorted_len);
    assert_eq!(presorted_buf[..presorted_len], sorted_buf[..sorted_len]);
}

/***************************************************************************************************
 * The error axis: malformed input versus a schema violation
 *
 * The two families of accessor used to disagree about how to report a plain type
 * mismatch -- `TryFrom<Item>` said `UnexpectedItem`, the typed accessors said
 * `InvalidAdditionalInfo`, the variant that means the header itself was broken.
 * These tests pin that they now agree, and that they agree on the right thing.
 **************************************************************************************************/

#[test]
fn typed_accessor_reports_a_mismatch_with_both_major_types() {
    let data = [0x61, 0x61]; // "a"
    let mut dec = Decoder::new(&data);
    assert_eq!(
        dec.uint(),
        Err(DecodeError::TypeMismatch {
            expected: Major::Unsigned,
            found: Major::Text,
        })
    );
}

#[test]
fn every_accessor_family_reports_the_same_mismatch() {
    // One input, four routes to the same conclusion: the typed accessor, the
    // `next_*` wrapper, the `Decode` impl and `TryFrom<Item>`.
    let data = [0x61, 0x61]; // "a"
    let expected = Err(DecodeError::TypeMismatch {
        expected: Major::Unsigned,
        found: Major::Text,
    });

    assert_eq!(Decoder::new(&data).uint(), expected);
    assert_eq!(Decoder::new(&data).next_uint(), expected);
    assert_eq!(Decoder::new(&data).decode_item::<u64>(), expected);
    assert_eq!(u64::try_from(Item::Text("a")), expected);
}

#[test]
fn mismatch_within_major_type_seven_is_unexpected_item() {
    // false, null, undefined, the simple values and the floats share major type
    // 7, so there is no major type to report and the finer-grained variant is
    // the only honest answer.
    let undefined = [0xf7];
    assert_eq!(
        Decoder::new(&undefined).null(),
        Err(DecodeError::UnexpectedItem)
    );
    assert_eq!(
        Decoder::new(&undefined).bool(),
        Err(DecodeError::UnexpectedItem)
    );
    let null = [0xf6];
    assert_eq!(
        Decoder::new(&null).next_undefined(),
        Err(DecodeError::UnexpectedItem)
    );
    assert_eq!(
        Decoder::new(&null).next_simple(),
        Err(DecodeError::UnexpectedItem)
    );
}

#[test]
fn a_major_type_seven_accessor_still_reports_a_real_type_mismatch() {
    let data = [0x01];
    assert_eq!(
        Decoder::new(&data).null(),
        Err(DecodeError::TypeMismatch {
            expected: Major::Simple,
            found: Major::Unsigned,
        })
    );
    assert_eq!(
        Decoder::new(&data).bool(),
        Err(DecodeError::TypeMismatch {
            expected: Major::Simple,
            found: Major::Unsigned,
        })
    );
}

#[test]
fn malformed_additional_info_is_still_reported_as_malformed() {
    // The point of the new variants is that this one stops being overloaded:
    // additional info 28 is reserved, so the input is not CBOR at all.
    let data = [0x1c];
    assert_eq!(
        Decoder::new(&data).uint(),
        Err(DecodeError::InvalidAdditionalInfo)
    );
}

#[test]
fn a_negative_too_large_for_i64_is_out_of_range() {
    // Well-formed CBOR this crate's representation cannot hold. `neg_int` always
    // said so; `next` and `next_int` used to call it malformed.
    let data = [0x3b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
    assert_eq!(Decoder::new(&data).neg_int(), Err(DecodeError::OutOfRange));
    assert_eq!(Decoder::new(&data).next_int(), Err(DecodeError::OutOfRange));
    assert_eq!(
        Decoder::new(&data).next().err(),
        Some(DecodeError::OutOfRange)
    );
}

#[test]
fn item_mismatch_picks_the_variant_from_the_major_types() {
    assert_eq!(
        Item::Bytes(&[1]).mismatch(Major::Text),
        DecodeError::TypeMismatch {
            expected: Major::Text,
            found: Major::Bytes,
        }
    );
    assert_eq!(
        Item::Bool(true).mismatch(Major::Simple),
        DecodeError::UnexpectedItem
    );
    assert_eq!(
        Item::Tag(Decoder::new(&[0xc1, 0x01]).next_tag().unwrap()).major(),
        Major::Tag
    );
}

#[test]
fn a_mismatch_message_names_both_major_types() {
    let err = DecodeError::TypeMismatch {
        expected: Major::Map,
        found: Major::Array,
    };
    assert_eq!(err.to_string(), "expected map, found array");
    assert_eq!(Major::Simple.name(), "simple or float value");
}
