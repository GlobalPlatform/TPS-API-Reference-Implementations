/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The gate that would have caught `Item<'_>: EncodeItem` not existing.
//!
//! Nothing in this crate used to compile its own generated code, so a generator
//! could emit Rust that did not build and every test still passed. This test
//! checks in the generated codecs for one schema as `tests/generated/mod.rs` and
//! declares them with `mod generated;`, so the ordinary `cargo test` build
//! compiles them — and then decodes and re-encodes real documents through them.
//!
//! The checked-in module is not hand-written. It is the decoder generator's
//! output with the encoder generator's `impl` blocks appended, and
//! [`generated_module_is_the_generators_own_output`] regenerates it and compares,
//! so it cannot drift. The splice is needed only because both generators emit
//! the same struct definitions; the test asserts they are in fact identical.

// `rustfmt::skip` on the declaration stops rustfmt descending into the file at
// all, which it otherwise would: the generators put `if len != 2 { return ...; }`
// and a sizing pair like `s.uint(1u64)?; self.key_1.size(s)?;` on single lines,
// and rustfmt expands both. Formatting the module would make
// `generated_module_is_the_generators_own_output` fail for no reason other than
// that the file had been formatted after being generated. Making the generators
// emit rustfmt-clean output is the better end state and is worth doing on its
// own; until then the file stays exactly as `cddl gen-decoder` wrote it.
#[allow(dead_code)]
#[rustfmt::skip]
mod generated;

use generated::{Pair, Report};
use tps_cddl::{
    Config, FeatureManifest, gen_decoder::gen_decoder, gen_encoder::gen_encoder, lexer::lex,
    parser::build_cddl,
};
use tps_minicbor::{DecodeError, Decoder, Item, encode, encoded_len};

const SCHEMA: &str = "tests/fixtures/generated_codecs.cddl";
const MODULE: &str = "tests/generated/mod.rs";

/// `Report` as a canonically ordered map, with the optional member present.
///
/// Key order is RFC 8949 section 4.2.1 on the encoded key, so the head leads:
/// `01`, `02`, `03`, then `20` (the negative key -1), then the text key.
const REPORT_CBOR: &[u8] = &[
    0xa5, // map(5)
    0x01, 0x07, // 1: 7
    0x02, 0x82, 0x61, 0x61, 0x61, 0x62, // 2: ["a", "b"]
    0x03, 0x61, 0x6e, // 3: "n"
    0x20, 0xf5, // -1: true
    0x64, 0x6e, 0x6f, 0x74, 0x65, 0x61, 0x78, // "note": "x"
];

// ─── The module really is the generators' output ──────────────────────────────

/// Extracts the `EncodeItem` impl blocks from encoder output, dropping the
/// struct definitions the decoder generator has already emitted.
fn encode_impls(src: &str) -> String {
    let mut out = String::new();
    let mut capturing = false;
    for line in src.split('\n') {
        if line.starts_with("impl") && line.contains("EncodeItem") {
            capturing = true;
        }
        if capturing {
            out.push_str(line);
            out.push('\n');
            if line == "}" {
                capturing = false;
                out.push('\n');
            }
        }
    }
    out
}

fn generate_both() -> (String, String) {
    let src = std::fs::read_to_string(SCHEMA).expect("the schema fixture");
    let pairs = lex(&src).unwrap_or_else(|e| panic!("lex: {e}"));
    let cddl = build_cddl(pairs).unwrap_or_else(|e| panic!("build: {e}"));
    let config = Config::strict();
    let manifest = FeatureManifest::from_json("{}").expect("an empty manifest");
    (
        gen_decoder(&cddl, None, &config, &manifest).expect("a decoder"),
        gen_encoder(&cddl, None, &config, &manifest).expect("an encoder"),
    )
}

#[test]
fn generated_module_is_the_generators_own_output() {
    let (decoder, encoder) = generate_both();
    let expected = format!(
        "{}\n\n{}\n",
        decoder.trim_end_matches('\n'),
        encode_impls(&encoder).trim_end_matches('\n')
    );
    // The generators always emit `\n`, but `.gitattributes` gives each checkout
    // its platform's endings, so on Windows the file on disk is CRLF.
    let actual = std::fs::read_to_string(MODULE)
        .expect("the checked-in module")
        .replace("\r\n", "\n");
    assert_eq!(
        actual, expected,
        "{MODULE} is stale — regenerate it from {SCHEMA}"
    );
}

#[test]
fn both_generators_agree_on_the_struct_definitions() {
    // What makes the splice above sound. If this ever stops holding, the two
    // halves have to live in separate modules instead.
    let (decoder, encoder) = generate_both();
    for struct_def in [
        "pub struct Report<'a> {",
        "pub struct Pair(pub u64, pub u64);",
    ] {
        assert!(decoder.contains(struct_def), "decoder: {decoder}");
        assert!(encoder.contains(struct_def), "encoder: {encoder}");
    }
}

// ─── The generated code works ─────────────────────────────────────────────────

#[test]
fn generated_decoder_reads_integer_keyed_members() {
    // The whole class of defect this schema exists for: integer member keys
    // used to be dropped silently, so `Report` was generated as an empty
    // struct whose decoder read the map and discarded every entry.
    let report = Decoder::new(REPORT_CBOR)
        .decode_item::<Report>()
        .expect("a Report");
    assert_eq!(report.key_1, 7);
    assert_eq!(report.key_3, "n");
    assert_eq!(report.note, "x");
    assert_eq!(report.key_neg_1, Some(true));
    assert!(matches!(report.key_2, Item::Array(_)));
}

#[test]
fn generated_codecs_round_trip_byte_for_byte() {
    let report = Decoder::new(REPORT_CBOR)
        .decode_item::<Report>()
        .expect("a Report");
    let mut buf = [0u8; 128];
    let n = encode(&report, &mut buf[..]).expect("an encode");
    assert_eq!(&buf[..n], REPORT_CBOR);
}

#[test]
fn generated_encoder_emits_canonical_key_order() {
    // The struct's fields are in CDDL order — `3`, `1`, `"note"`, `2`, `-1` —
    // and the encoder emits them in canonical order regardless. It also takes
    // the presorted path, so an encoder that got this wrong would fail rather
    // than emit a non-canonical map.
    let report = Report {
        key_3: "n",
        key_1: 7,
        note: "x",
        key_2: Decoder::new(&[0x80]).next().expect("an empty array"),
        key_neg_1: None,
    };
    let mut buf = [0u8; 128];
    let n = encode(&report, &mut buf[..]).expect("an encode");
    assert_eq!(
        &buf[..n],
        &[
            0xa4, // map(4) — the optional member is absent
            0x01, 0x07, 0x02, 0x80, 0x03, 0x61, 0x6e, 0x64, 0x6e, 0x6f, 0x74, 0x65, 0x61, 0x78,
        ]
    );
}

#[test]
fn generated_sizer_and_encoder_agree() {
    // The two-pass contract: `size()` must never under-count, or a caller
    // sizing a buffer from it would overflow on encode.
    let report = Decoder::new(REPORT_CBOR)
        .decode_item::<Report>()
        .expect("a Report");
    let mut buf = [0u8; 128];
    let n = encode(&report, &mut buf[..]).expect("an encode");
    let sized = encoded_len(&report).expect("a size");
    assert!(sized >= n, "size() under-counted: {sized} < {n}");
}

#[test]
fn generated_decoder_ignores_an_unrecognised_member() {
    // The skip has to step over the whole value. `d.next()` reads one item,
    // which for a nested array is only its head, so the old code resynchronised
    // on the array's first element and then mismatched everything after it.
    let mut with_extra = vec![0xa6]; // map(6)
    with_extra.extend_from_slice(&REPORT_CBOR[1..]);
    with_extra.extend_from_slice(&[0x18, 0x63, 0x83, 0x01, 0x02, 0x03]); // 99: [1, 2, 3]
    let report = Decoder::new(&with_extra)
        .decode_item::<Report>()
        .expect("a Report");
    assert_eq!(report.key_1, 7);
    assert_eq!(report.note, "x");
}

#[test]
fn generated_decoder_reports_a_missing_member_as_a_schema_violation() {
    // Well-formed CBOR that does not match the schema. It used to be reported
    // as `InvalidAdditionalInfo`, which claims the CBOR header was malformed.
    let err = Decoder::new(&[0xa1, 0x01, 0x07])
        .decode_item::<Report>()
        .expect_err("a missing member");
    assert_eq!(err, DecodeError::UnexpectedItem);
}

#[test]
fn generated_array_decoder_reports_the_wrong_arity_as_a_schema_violation() {
    let err = Decoder::new(&[0x83, 0x01, 0x02, 0x03])
        .decode_item::<Pair>()
        .expect_err("three elements in a pair");
    assert_eq!(err, DecodeError::UnexpectedItem);

    let pair = Decoder::new(&[0x82, 0x01, 0x02])
        .decode_item::<Pair>()
        .expect("a Pair");
    assert_eq!((pair.0, pair.1), (1, 2));
}

#[test]
fn generated_codecs_pass_an_opaque_member_through() {
    // `[* tstr]` has no generated type, so it degrades to `tps_minicbor::Item`.
    // That used to be the end of the road: `Item` had no `EncodeItem` impl, so
    // the generated encoder did not compile at all.
    let report = Decoder::new(REPORT_CBOR)
        .decode_item::<Report>()
        .expect("a Report");
    let Item::Array(array) = report.key_2 else {
        panic!("expected an array, got {:?}", report.key_2);
    };
    let elements: Result<Vec<&str>, _> = array.iter_decode::<&str>().collect();
    assert_eq!(elements.expect("two text strings"), vec!["a", "b"]);
}
