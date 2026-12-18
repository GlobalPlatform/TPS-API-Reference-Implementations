# tps_cddl

Tooling to parse, validate, and generate code from CDDL
([RFC 8610](https://www.rfc-editor.org/rfc/rfc8610.txt)), with optional
support for the RFC 9165 and RFC 9682 extensions and the CDDL modules draft
(`draft-ietf-cbor-cddl-modules-06`'s `;# import`/`;# include` directives).

## License

`tps_cddl` is MIT licensed. See LICENSE.

## What is provided

- Binary
  - `cddl`, a command line tool with subcommands:
    - `validate` — parse and validate a CDDL file, optionally dumping the AST
      or listing `.feature` (RFC 9165 §4) usages.
    - `check-cbor` — validate a CBOR file (binary or hex) against a CDDL
      schema/rule.
    - `check-json` — validate a JSON file against a CDDL schema/rule.
    - `gen-decoder` / `gen-encoder` — generate a `tps_minicbor`-based CBOR
      decoder/encoder for a CDDL schema, optimized for code size.
    - `lint` — report where a schema's drafting makes the generated code less
      efficient, currently what each map costs a deterministic encoder
      (RFC 8949 §4.2). Findings are advice about drafting, not errors, so they
      do not change the exit code.
  - `--rfc9165`, `--rfc9682`, `--all-extensions`, `--include-path` and
    `--json` flags are accepted globally across subcommands. `--include-path`
    and `--json` act everywhere they are meaningful; the three extension flags
    reach the validator and nothing else — see "What the extension flags
    actually do" below.
- Library
  - A complete parser for RFC 8610 CDDL, including generics. The grammar
    accepts the RFC 9165 and RFC 9682 extensions unconditionally; what the
    extensions gate is whether the validator *warns*, and that is a run-time
    `Config` (`Config::strict()` / `Config::all()`, or the fields set
    individually), not a compile-time choice.
  - An Abstract Syntax Tree type definition representing the output from
    parsing a CDDL file.
  - Span-accurate error reporting via `miette`-backed diagnostics.
  - CBOR and JSON validators, and `tps_minicbor` decoder/encoder generators.
  - Optional CDDL module resolution (`modules` feature): `;# import`/
    `;# include` directives across multiple files.
- Test cases
  - CDDL files extracted from RFC 8610 and others, exercised by the crate's
    integration tests.

## What the extension flags actually do

`--rfc9165`, `--rfc9682` and `--all-extensions` build a `Config`, and `Config`
is read by the validator alone. In the validator it suppresses three warnings:
an empty schema, a non-literal tag or simple-value head number, and the RFC
9165 control operators being treated as unknown.

Every other consumer takes a `Config` and ignores it — `check_cbor`,
`check_json`, `gen_decoder` and `gen_encoder` each name the parameter
`_config`, and `lint` takes none at all. So `check-cbor --rfc9165` and
`check-cbor` behave identically, and neither rejects an extension construct for
want of a flag. The matcher's own handling of a construct it does not implement
is a separate matter: `a = 1 .plus 2` checked against CBOR `3` reports a
mismatch against the left operand under both invocations.

The `rfc9165`, `rfc9682` and `all_extensions` entries in `Cargo.toml` are
declared but referenced by no `cfg` in the crate; they are from the Phase 1
scaffold, before the gating became a run-time `Config`. `modules` is the one
feature here that is really conditional compilation.

## Machine-readable output

`--json` replaces the prose and the graphical diagnostics with one line of
JSON on stdout. It overrides `--quiet`, since JSON *is* the output, and it
leaves stderr empty: a failure is reported in the same place as a success, so
a caller reads one line from one stream whatever happened.

Two separate fields, because they answer different questions:

- `ok` — whether the run got as far as a verdict. `false` carries an `error`
  object with a stable `kind` and no verdict at all.
- `valid` — the verdict itself, where there is one.

Exit codes are unchanged: 0 for a valid document or a successful generate, 1
for anything else.

`check-cbor --json` additionally reports the failing match attempts, deepest
first, each with the absolute byte range of the input it was matching — the
one part of a failure a caller cannot work out for itself. It also reports a
`semantics` block describing what this engine means by "matches": RFC 8610
does not settle how a matcher resolves a group choice, assigns map entries or
settles an occurrence count, and this engine commits to one reading of each.
Its `divergences` array is the set of known departures from the specification,
and is now **empty** — all twelve defects recorded in `CBOR_CHECK_DEFECTS.md`
are fixed. It is reported as an empty array rather than omitted, because "no
known divergences" and "this engine does not say" are different claims, and
because it is a statement about the defects found rather than a proof. A
verdict without that reading attached invites more trust than it has earned.
`check-json` reports `semantics: null`, because it is a different matcher and
its reading of the same undetermined questions has not been established.

Three flag combinations are refused rather than guessed at, because both sides
want stdout: `--json` with `--passthrough`, `--json` with `--dump-ast`, and
`--json` on a generator without `--output`. Generated code is never inlined
into a response; the summary says where the file is and how large it is.
