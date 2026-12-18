/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
//! The tool set: five declarations and the argument plumbing they share.
//!
//! # Why five
//!
//! A tool's schema is spent on *every* request of a session, whether or not the tool is called,
//! so the set is a fixed tax on the context window. Five is what is left after removing
//! everything a CLI with `--json` can already do. The survivors are the four things no CLI here
//! can do at all -- bounded structural inspection, pinpointed CDDL failure, corpus lookup -- plus
//! the two COSE operations that must hold key material, which is the whole reason they are not
//! CLI calls: a CLI needs `--key <file>`, and handing an agent the path to a private key is the
//! thing the keystore gate exists to prevent.
//!
//! See `README.md` for the measured cost of the set.
//!
//! # Why flat source properties and not `oneOf`
//!
//! Each operand is given as sibling optional strings -- `path`, `hex`, `edn` -- with "exactly
//! one" stated in the description and enforced by [`resolve`]. JSON Schema can express that
//! properly with `oneOf`, but MCP clients vary in how much of a schema they relay to the model,
//! and a constraint the model never sees is a constraint it cannot satisfy. A flat shape degrades
//! to a readable description; a nested one degrades to nothing.

use serde_json::{Map, Value, json};

use crate::rpc::RpcError;

/// Every tool name, in the order `tools/list` reports them.
pub const TOOL_NAMES: [&str; 5] = [
    "cbor_inspect",
    "cddl_check",
    "cddl_corpus_search",
    "cose_sign",
    "cose_verify",
];

/// How one operand was supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// A filesystem path, read by the server.
    Path,
    /// Base-16, which is how binary crosses a JSON boundary.
    Hex,
    /// CBOR extended diagnostic notation, per RFC 8949 §8.
    Edn,
    /// Source text, for an operand that is text to begin with.
    Text,
}

impl SourceKind {
    /// The property suffix, which is also the whole property name for an unprefixed operand.
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Hex => "hex",
            Self::Edn => "edn",
            Self::Text => "text",
        }
    }

    fn describe(self, what: &str) -> String {
        match self {
            Self::Path => format!("Path to a file holding the {what}."),
            Self::Hex => format!("The {what} as a hex string."),
            Self::Edn => format!("The {what} as CBOR extended diagnostic notation."),
            Self::Text => format!("The {what} as source text."),
        }
    }
}

/// One operand, resolved from the request but not yet read or decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source<'a> {
    pub kind: SourceKind,
    pub value: &'a str,
}

/// The property name for `kind` under `prefix`; an empty prefix gives the bare suffix.
fn field(prefix: &str, kind: SourceKind) -> String {
    if prefix.is_empty() {
        kind.suffix().to_owned()
    } else {
        format!("{prefix}_{}", kind.suffix())
    }
}

/// Find the one source property `params` carries among `kinds`.
///
/// Rejects both none and more than one, and names the alternatives either way, because a model
/// that guessed wrong needs to be told what it may use rather than that it was wrong. Two
/// sources is an error rather than a precedence rule: silently preferring one would make the
/// server answer a question that was not asked.
pub fn resolve<'a>(
    params: &'a Value,
    prefix: &str,
    kinds: &[SourceKind],
) -> Result<Source<'a>, RpcError> {
    let mut found: Option<Source<'a>> = None;
    for &kind in kinds {
        let name = field(prefix, kind);
        let Some(value) = params.get(&name) else {
            continue;
        };
        let Some(text) = value.as_str() else {
            return Err(RpcError::invalid_params(format!(
                "`{name}` must be a string"
            )));
        };
        if found.is_some() {
            return Err(RpcError::invalid_params(format!(
                "give exactly one of {}, not several",
                alternatives(prefix, kinds)
            )));
        }
        found = Some(Source { kind, value: text });
    }

    found.ok_or_else(|| {
        RpcError::invalid_params(format!(
            "give exactly one of {}",
            alternatives(prefix, kinds)
        ))
    })
}

fn alternatives(prefix: &str, kinds: &[SourceKind]) -> String {
    kinds
        .iter()
        .map(|&kind| format!("`{}`", field(prefix, kind)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A required string argument.
pub fn require_str<'a>(params: &'a Value, name: &str) -> Result<&'a str, RpcError> {
    match params.get(name) {
        Some(Value::String(text)) => Ok(text),
        Some(_) => Err(RpcError::invalid_params(format!(
            "`{name}` must be a string"
        ))),
        None => Err(RpcError::invalid_params(format!("`{name}` is required"))),
    }
}

/// An optional string argument, absent or `null` giving `None`.
pub fn optional_str<'a>(params: &'a Value, name: &str) -> Result<Option<&'a str>, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(RpcError::invalid_params(format!(
            "`{name}` must be a string"
        ))),
    }
}

/// An optional count, clamped to `1..=max` rather than rejected when out of range.
///
/// Clamping, because every one of these bounds output size: a caller asking for more than the
/// server will give gets the server's maximum and a usable answer, not an error. The response
/// says what was applied, so the clamp is visible rather than silent.
pub fn optional_count(params: &Value, name: &str, default: u64, max: u64) -> Result<u64, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .map(|n| n.clamp(1, max))
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a whole number"))),
    }
}

/// An optional byte offset, where `0` is a legitimate value.
///
/// Separate from [`optional_count`] because that clamps to `1..=max`, which is right for a limit
/// and wrong for a position: the first item of a document is at offset 0, and a clamp would
/// silently move a request for the root to the item after it. Unbounded above, because the
/// document's length is what makes an offset too large and the body checks it against that.
pub fn optional_offset(params: &Value, name: &str) -> Result<Option<u64>, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a byte offset"))),
    }
}

/// An optional boolean.
pub fn optional_bool(params: &Value, name: &str, default: bool) -> Result<bool, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(RpcError::invalid_params(format!(
            "`{name}` must be true or false"
        ))),
    }
}

/// The `tools/list` result.
pub fn list() -> Value {
    json!({ "tools": TOOL_NAMES.iter().map(|name| definition(name)).collect::<Vec<_>>() })
}

/// The declaration for one tool.
///
/// Panics on an unknown name, which cannot happen: the only caller iterates [`TOOL_NAMES`], and
/// a test asserts the two agree.
fn definition(name: &str) -> Value {
    match name {
        "cbor_inspect" => cbor_inspect(),
        "cddl_check" => cddl_check(),
        "cddl_corpus_search" => cddl_corpus_search(),
        "cose_sign" => cose_sign(),
        "cose_verify" => cose_verify(),
        other => unreachable!("{other} is in TOOL_NAMES but has no definition"),
    }
}

fn tool(name: &str, title: &str, description: &str, properties: Map<String, Value>) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            // No `required`: every operand here is one of several alternatives, so a client-side
            // required check would reject valid calls. `resolve` enforces the real rule.
            "additionalProperties": false,
        },
    })
}

/// Build the sibling source properties for one operand.
fn sources(prefix: &str, kinds: &[SourceKind], what: &str) -> Map<String, Value> {
    let mut properties = Map::new();
    for &kind in kinds {
        properties.insert(
            field(prefix, kind),
            json!({ "type": "string", "description": kind.describe(what) }),
        );
    }
    properties
}

fn with(mut base: Map<String, Value>, extra: Map<String, Value>) -> Map<String, Value> {
    base.extend(extra);
    base
}

fn props(entries: &[(&str, Value)]) -> Map<String, Value> {
    entries
        .iter()
        .map(|(name, schema)| ((*name).to_owned(), schema.clone()))
        .collect()
}

/// The three ways a CBOR document can arrive.
///
/// Public because the tool bodies pass it back to [`resolve`]: the declaration and the resolution
/// have to agree about which properties exist, and one constant is how that is guaranteed rather
/// than hoped for.
pub const CBOR_SOURCES: [SourceKind; 3] = [SourceKind::Path, SourceKind::Hex, SourceKind::Edn];

/// The two ways a CDDL schema can arrive.
pub const SCHEMA_SOURCES: [SourceKind; 2] = [SourceKind::Path, SourceKind::Text];

/// The three ways a payload to be signed can arrive.
///
/// No `edn`: a payload is bytes, and a caller that wants CBOR as a payload can say so in hex. The
/// distinction matters because a signature covers exactly the bytes it covers.
pub const PAYLOAD_SOURCES: [SourceKind; 3] = [SourceKind::Path, SourceKind::Hex, SourceKind::Text];

fn cbor_inspect() -> Value {
    tool(
        "cbor_inspect",
        "Inspect a CBOR, COSE or key artifact",
        "Structural view of a CBOR document with absolute byte offsets, bounded by depth and \
         item count so a large document cannot flood the reply; the response says how many \
         children it elided and what to ask for next. COSE_Sign1, COSE_Encrypt0 and COSE_Key are \
         detected automatically and their headers decoded. Prefer this over converting a whole \
         document to diagnostic notation, which runs about twice the size of the CBOR and is \
         unbounded. Give exactly one of path, hex or edn.",
        with(
            sources("", &CBOR_SOURCES, "CBOR document"),
            props(&[
                (
                    "at_offset",
                    json!({
                        "type": "integer",
                        "description": "CBOR byte offset of the subtree to open, as printed after \
                                        `@` by an earlier call or reported by cddl_check. Omit for \
                                        the document root.",
                    }),
                ),
                (
                    "depth",
                    json!({
                        "type": "integer",
                        "description": "Levels below the starting point to expand. Default 3.",
                    }),
                ),
                (
                    "max_items",
                    json!({
                        "type": "integer",
                        "description": "Most children to show per container before eliding the \
                                        rest. Default 32.",
                    }),
                ),
                (
                    "redact",
                    json!({
                        "type": "boolean",
                        "description": "Suppress COSE_Key private parameters. Default true; set \
                                        false only when the private half is what you are \
                                        checking.",
                    }),
                ),
            ]),
        ),
    )
}

fn cddl_check() -> Value {
    tool(
        "cddl_check",
        "Validate CBOR against a CDDL schema",
        "Check a CBOR document against a CDDL schema and report where it failed: the failing \
         rule, the path to the offending item, its byte offset in the CBOR, the corresponding \
         offset and line in diagnostic notation, and an excerpt around it. Also reports which \
         start rule was used and a `semantics` block naming the matcher's reading of the \
         ambiguous parts of CDDL, which you should read before trusting a pass. Give exactly one \
         of schema_path or schema_text, and exactly one of cbor_path, cbor_hex or cbor_edn.",
        with(
            with(
                sources("schema", &SCHEMA_SOURCES, "CDDL schema"),
                sources("cbor", &CBOR_SOURCES, "CBOR document to check"),
            ),
            props(&[
                (
                    "root",
                    json!({
                        "type": "string",
                        "description": "Rule to start from. Omit to use the schema's first rule, \
                                        which the response reports.",
                    }),
                ),
                (
                    "semantics",
                    json!({
                        "type": "string",
                        "enum": ["brief", "full", "none"],
                        "description": "How much of the matcher's reading to report. Default \
                                        brief: the engine, its policy, and which known \
                                        divergences could make a pass wrong. `full` adds the \
                                        readings and open specification questions in full; it is \
                                        static, so ask for it once per investigation, not per \
                                        check.",
                    }),
                ),
            ]),
        ),
    )
}

fn cddl_corpus_search() -> Value {
    tool(
        "cddl_corpus_search",
        "Search CDDL from the IETF corpus",
        "Search real CDDL extracted from IETF RFCs and active drafts for a construction, rule \
         name or idiom, and get back matching excerpts with the document, section and URL. Use it \
         to find how a construction is used in practice before writing new CDDL, or to find a \
         test case for a construction you are implementing. Excerpts are IETF Trust material: \
         attribute the IETF and the source document when reproducing one.",
        props(&[
            (
                "query",
                json!({
                    "type": "string",
                    "description": "Text to look for, matched case-insensitively against the \
                                    CDDL source.",
                }),
            ),
            (
                "tier",
                json!({
                    "type": "string",
                    "enum": ["any", "closed", "fragment"],
                    "description": "`closed` restricts to blocks that parse standalone; \
                                    `fragment` to ones that depend on definitions elsewhere. \
                                    Default any.",
                }),
            ),
            (
                "document",
                json!({
                    "type": "string",
                    "description": "Restrict to one document by slug, e.g. `rfc9052`.",
                }),
            ),
            (
                "limit",
                json!({
                    "type": "integer",
                    "description": "Most hits to return. Default 10.",
                }),
            ),
        ]),
    )
}

fn cose_sign() -> Value {
    tool(
        "cose_sign",
        "Sign a payload as COSE_Sign1",
        "Sign a payload with a stored key, producing a COSE_Sign1 message written to the session \
         artifact directory; the reply gives the path and size, and the bytes only when small. \
         The key is named by alias and never leaves the server. Give exactly one of \
         payload_path, payload_hex or payload_text.",
        with(
            sources("payload", &PAYLOAD_SOURCES, "payload to sign"),
            props(&[
                (
                    "key",
                    json!({
                        "type": "string",
                        "description": "Alias of the signing key.",
                    }),
                ),
                (
                    "store",
                    json!({
                        "type": "string",
                        "enum": ["agent", "user"],
                        "description": "Which key store the alias is in. Default agent. The user \
                                        store is unavailable unless the operator enabled the \
                                        alias at launch.",
                    }),
                ),
                (
                    "aad",
                    json!({
                        "type": "string",
                        "description": "Externally supplied additional authenticated data, as \
                                        hex. Must be presented again to verify.",
                    }),
                ),
            ]),
        ),
    )
}

fn cose_verify() -> Value {
    tool(
        "cose_verify",
        "Verify a COSE_Sign1 message",
        "Verify a COSE_Sign1 message and report the verdict, the algorithm, and how the key was \
         identified. With no key alias, every permitted key is tried and the reply says which one \
         matched and whether it matched by key id or by trial verification. A failed signature is \
         an answer, not an error: the reply is a negative verdict and releases no payload. Give \
         exactly one of path, hex or edn.",
        with(
            sources("", &CBOR_SOURCES, "COSE_Sign1 message"),
            props(&[
                (
                    "key",
                    json!({
                        "type": "string",
                        "description": "Alias of the verification key. Omit to trial every \
                                        permitted key.",
                    }),
                ),
                (
                    "store",
                    json!({
                        "type": "string",
                        "enum": ["agent", "user"],
                        "description": "Which key store to use. Default agent.",
                    }),
                ),
                (
                    "aad",
                    json!({
                        "type": "string",
                        "description": "The externally supplied additional authenticated data \
                                        used when signing, as hex.",
                    }),
                ),
            ]),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<Value> {
        list()["tools"].as_array().expect("an array").clone()
    }

    #[test]
    fn every_name_has_a_definition_and_every_definition_a_name() {
        let listed = tools();
        assert_eq!(listed.len(), TOOL_NAMES.len());
        for (tool, name) in listed.iter().zip(TOOL_NAMES) {
            assert_eq!(tool["name"], name, "order follows TOOL_NAMES");
        }
    }

    /// The fields a client needs to render a tool and a model needs to pick one. A tool with no
    /// description is a tool the model will call at random.
    #[test]
    fn every_tool_declares_a_title_a_description_and_an_object_schema() {
        for tool in tools() {
            let name = tool["name"].as_str().expect("a name");
            assert!(
                tool["title"].as_str().is_some_and(|t| !t.is_empty()),
                "{name} has no title"
            );
            let description = tool["description"].as_str().unwrap_or_default();
            assert!(
                description.len() > 80,
                "{name}'s description is too thin to choose on: {description:?}"
            );
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(
                tool["inputSchema"]["properties"].is_object(),
                "{name} has no properties"
            );
        }
    }

    /// Every property must be typed and described, or a client cannot relay it usefully.
    #[test]
    fn every_property_is_typed_and_described() {
        for tool in tools() {
            let name = tool["name"].as_str().expect("a name");
            let properties = tool["inputSchema"]["properties"]
                .as_object()
                .expect("properties");
            assert!(!properties.is_empty(), "{name} takes nothing");
            for (property, schema) in properties {
                assert!(
                    matches!(
                        schema["type"].as_str(),
                        Some("string" | "integer" | "boolean")
                    ),
                    "{name}.{property} has no usable type"
                );
                assert!(
                    schema["description"]
                        .as_str()
                        .is_some_and(|d| !d.is_empty()),
                    "{name}.{property} has no description"
                );
            }
        }
    }

    /// `additionalProperties: false` with no `required` is deliberate, and both halves matter: a
    /// misspelled argument is rejected rather than ignored, and a one-of operand is not demanded
    /// under a name the caller may legitimately not use.
    #[test]
    fn no_schema_demands_a_specific_source_property() {
        for tool in tools() {
            let name = tool["name"].as_str().expect("a name");
            assert!(
                tool["inputSchema"].get("required").is_none(),
                "{name} marks a one-of operand required"
            );
            assert_eq!(
                tool["inputSchema"]["additionalProperties"], false,
                "{name} would silently accept a misspelled argument"
            );
        }
    }

    /// The schema set is spent on every request of a session, so a change in its size is a change
    /// in the cost of the whole server. Pinned so that growth is a decision, not a drift.
    ///
    /// The bound is bytes, which is what can be measured here; `README.md` carries the token
    /// estimate and states the bytes-per-token assumption behind it.
    #[test]
    fn the_schema_set_stays_within_its_budget() {
        let serialised = serde_json::to_string(&list()).expect("serialisable");
        assert!(
            serialised.len() < 6_500,
            "tools/list is {} bytes; raise the budget deliberately or trim a description",
            serialised.len()
        );
    }

    #[test]
    fn exactly_one_source_is_required_and_it_is_the_one_returned() {
        let one = json!({ "path": "a.cbor" });
        assert_eq!(
            resolve(&one, "", &CBOR_SOURCES).expect("one is enough"),
            Source {
                kind: SourceKind::Path,
                value: "a.cbor"
            }
        );

        let none = json!({ "depth": 2 });
        let error = resolve(&none, "", &CBOR_SOURCES).expect_err("none is not enough");
        assert_eq!(error.code, crate::rpc::code::INVALID_PARAMS);
        for name in ["`path`", "`hex`", "`edn`"] {
            assert!(
                error.message.contains(name),
                "the error must name the alternatives: {}",
                error.message
            );
        }

        let two = json!({ "path": "a.cbor", "hex": "a1" });
        let error = resolve(&two, "", &CBOR_SOURCES).expect_err("two is ambiguous");
        assert!(error.message.contains("not several"), "{}", error.message);
    }

    #[test]
    fn a_prefixed_operand_is_resolved_under_its_own_name() {
        let params = json!({ "schema_text": "a = int", "cbor_path": "a.cbor" });
        let schema =
            resolve(&params, "schema", &[SourceKind::Path, SourceKind::Text]).expect("the schema");
        assert_eq!(schema.kind, SourceKind::Text);
        let cbor = resolve(&params, "cbor", &CBOR_SOURCES).expect("the cbor");
        assert_eq!(cbor.value, "a.cbor");
    }

    /// One operand group: the prefix its properties carry and the kinds it accepts.
    type Group<'a> = (&'a str, &'a [SourceKind]);

    /// Every source property a schema declares must be one `resolve` will accept, or the tool
    /// advertises an argument it rejects.
    #[test]
    fn declared_source_properties_are_resolvable() {
        let cases: [(&str, &[Group<'_>]); 5] = [
            ("cbor_inspect", &[("", &CBOR_SOURCES)]),
            (
                "cddl_check",
                &[("schema", &SCHEMA_SOURCES), ("cbor", &CBOR_SOURCES)],
            ),
            ("cddl_corpus_search", &[]),
            ("cose_sign", &[("payload", &PAYLOAD_SOURCES)]),
            ("cose_verify", &[("", &CBOR_SOURCES)]),
        ];

        for (name, groups) in cases {
            let declared = definition(name);
            let properties = declared["inputSchema"]["properties"]
                .as_object()
                .expect("properties");
            for (prefix, kinds) in groups {
                for &kind in *kinds {
                    let property = field(prefix, kind);
                    assert!(
                        properties.contains_key(&property),
                        "{name} does not declare {property}"
                    );
                    let mut params = Map::new();
                    params.insert(property.clone(), json!("x"));
                    let params = Value::Object(params);
                    assert!(resolve(&params, prefix, kinds).is_ok(), "{name}.{property}");
                }
            }
        }
    }

    #[test]
    fn a_count_is_clamped_rather_than_rejected() {
        let params = json!({ "depth": 0, "max_items": 10_000, "limit": 7 });
        assert_eq!(optional_count(&params, "depth", 3, 16).expect("clamped"), 1);
        assert_eq!(
            optional_count(&params, "max_items", 32, 256).expect("clamped"),
            256
        );
        assert_eq!(optional_count(&params, "limit", 10, 50).expect("kept"), 7);
        assert_eq!(
            optional_count(&params, "absent", 3, 16).expect("default"),
            3
        );
        assert!(optional_count(&json!({ "depth": "deep" }), "depth", 3, 16).is_err());
    }

    /// Absent and explicit `null` must behave alike: a client that fills every property of a
    /// schema with `null` is common enough that treating it as a type error breaks real callers.
    #[test]
    fn null_is_the_same_as_absent_for_every_optional() {
        let nulls = json!({
            "root": Value::Null,
            "at_offset": Value::Null,
            "redact": Value::Null,
            "depth": Value::Null,
        });
        assert_eq!(optional_str(&nulls, "root").expect("none"), None);
        assert_eq!(optional_str(&nulls, "missing").expect("none"), None);
        assert_eq!(optional_offset(&nulls, "at_offset").expect("none"), None);
        assert!(optional_bool(&nulls, "redact", true).expect("default"));
        assert_eq!(optional_count(&nulls, "depth", 3, 16).expect("default"), 3);
    }

    /// Zero is the root's offset, so it must survive. [`optional_count`]'s clamp would turn a
    /// request for the whole document into a request for the item after it.
    #[test]
    fn a_byte_offset_of_zero_is_not_clamped_away() {
        let params = json!({ "at_offset": 0 });
        assert_eq!(
            optional_offset(&params, "at_offset").expect("zero"),
            Some(0)
        );
        assert_eq!(
            optional_offset(&json!({ "at_offset": 4_000_000 }), "at_offset").expect("large"),
            Some(4_000_000)
        );
        assert!(optional_offset(&json!({ "at_offset": -1 }), "at_offset").is_err());
        assert!(optional_offset(&json!({ "at_offset": "3" }), "at_offset").is_err());
    }

    #[test]
    fn a_required_string_reports_absence_and_the_wrong_type_differently() {
        let params = json!({ "query": 3 });
        assert!(
            require_str(&params, "query")
                .expect_err("not a string")
                .message
                .contains("must be a string")
        );
        assert!(
            require_str(&params, "other")
                .expect_err("absent")
                .message
                .contains("is required")
        );
        assert_eq!(
            require_str(&json!({ "query": "map" }), "query").expect("present"),
            "map"
        );
    }
}
