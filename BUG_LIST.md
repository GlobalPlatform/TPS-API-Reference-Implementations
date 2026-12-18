# Tooling bug list

Defects in the tools, found by using them rather than by testing them. They came
out of writing `whitepaper/gp-cbor-tooling-whitepaper.typ` (commit `354eed91`) —
running every documented command against a real GlobalPlatform schema, which is a
different exercise from running the test suite, and turned up things the suite
does not look for.

This list is for defects that cross crate boundaries or that nobody has scheduled
yet. Defects in one crate's own conformance to a specification belong in that
crate's document instead — `tps_cddl/CBOR_CHECK_DEFECTS.md` for `cbor_check`
against RFC 8610, the per-crate `PLAN.md` for work already planned.

Every entry below was reproduced on 2026-12-18 against the release build at
tooling 0.10.0, and each states the command that reproduces it. Where an entry
names a line of source, that line was read, not guessed.

| # | Priority | Component | Summary | Status |
|---|---|---|---|---|
| [B1](#b1--gen-decoder-cannot-handle-the-name-n-enumeration-idiom) | **High** | `tps_cddl` (`gen-decoder`) | The `&(name: n)` enumeration idiom generates an empty struct | open |
| [B2](#b2--diagnostics-from-an-included-module-are-attributed-to-the-including-file) | Medium | `tps_cddl` (diagnostics) | Diagnostics from an included module name the wrong file and a line that does not exist | open |
| [B3](#b3--cose-tool-signs-a-zero-length-payload-without-complaint) | Medium | `tps_cose_tool` | A zero-length payload is signed without complaint, which makes a `--passthrough` pipeline dangerous | open |
| [B4](#b4--prose-check-cbor-output-carries-no-position) | Medium | `tps_cddl` (CLI) | Prose `check-cbor` output carries no position, while `--json` carries two | open |
| [B5](#b5--cbor-ide-answers-no-help-or-version) | Medium | `tps_cbor_ide` | `--help` and `--version` are treated as filenames | open |
| [B6](#b6--the-tui-jump-scrolls-to-the-row-and-marks-no-byte) | Medium | `tps_cbor_tui` | Jumping to a diagnostic scrolls the hex view but highlights nothing | open |
| [B7](#b7--keystore--import-key-is-a-dead-end-with-no-file-dialog) | Medium | `tps_cbor_ide` | `Keystore → Import Key...` does nothing, silently, where no desktop portal exists | open |
| [B8](#b8--a-top-level-mismatch-squiggles-the-whole-document) | Medium | `tps_cbor_ide` | A top-level mismatch squiggles the whole EDN document instead of the member at fault | open |
| [B9](#b9--flat_tee_claimsedn-labels-claim-252-as-dbgstat) | Medium | `examples/` | `flat_tee_claims.edn` labels claim key 252 as `dbgstat`, which RFC 9711 numbers 263 | open |
| [B10](#b10--the-trace-rule-column-overpainted-its-neighbour-fixed) | — | `tps_cbor_ide` | The trace pane's rule column overpainted its neighbour | **fixed** |

---

## B1 — `gen-decoder` cannot handle the `&(name: n)` enumeration idiom

**Priority: high.** This is the one that stops a user getting work done.

`&(name: n)` — an enumeration group used as a value, so the specification reads
with names and the wire carries integers — is how GlobalPlatform EAP spells every
claim key, and how RFC 9290 and CoRIM spell theirs. It is also item G7 of the
whitepaper's own authoring guidance, so the tooling recommends an idiom one of its
tools cannot consume.

Reproduce with two eight-line schemas that differ only in that idiom:

```cddl
; enum.cddl
thing = {
    ? &(label: 200) => tstr,
    ? &(state: 202) => state_type,
}
state_type = &(
    off: 0,
    on:  1,
)
```

```
$ cddl gen-decoder --all-extensions enum.cddl
// TODO: unsupported rule `state_type` — generate manually
// TODO: unsupported map member — a type-based member key (`* tstr => ...`) is not supported; a literal key is needed to name a struct field
// TODO: unsupported map member — a type-based member key (`* tstr => ...`) is not supported; a literal key is needed to name a struct field
#[derive(Debug)]
pub struct Thing {
}
```

Spell the same two keys as plain integers (`? 200 => tstr`) and the generator does
the right thing: `pub struct Thing<'a> { pub key_200: Option<&'a str>, pub key_202:
Option<StateType> }` with a decode loop that matches `Item::Unsigned(200)`.

Three distinct faults, in the order they have to be fixed:

1. **`&(...)` in key position is misread as a type.** The diagnostic quotes
   `* tstr => ...`, a construct that does not appear in the schema at all, so it
   misdirects as well as refuses. An enumeration group in key position is a
   *literal* key — the most generable case there is.
2. **`&(...)` as a rule is refused outright** — "unsupported rule `state_type` —
   generate manually".
3. **Even with the group resolved, the union generator would collapse it.** With
   the keys spelled plainly, `state_type = 0 / 1` generates
   `pub enum StateType { Int0(u64) }` and the note "choice 1 in union `state_type`
   shares major type `unsigned` — skipped (use first)". An enumeration's arms
   always share a major type; discriminating them needs the *value*, not the
   major type, so fixing 1 and 2 without this would generate a type that accepts
   any `uint` where the schema admits two.

There is a fourth thing, which is an improvement rather than a defect but falls
out of the same fix: `&(label: 200)` carries the name the generated field should
have. `pub label: Option<&'a str>` is what the author wrote; `pub key_200` is what
a plain integer key can manage.

The effect on the target use case:

```
$ cddl gen-decoder --all-extensions whitepaper/examples/gp_eap_tee.cddl
// TODO: unsupported rule `$$Claims-Set-Claims` — generate manually
// TODO: unsupported map member — a map member with no key splices a group into the enclosing map, ...
pub struct ClaimsSet {
}
```

Every claim is dropped. `gen-decoder` is, today, unusable on a GlobalPlatform
attestation profile.

## B2 — diagnostics from an included module are attributed to the including file

```
$ cd examples && cddl validate --all-extensions gp_eap.cddl
  x rule `Nested-Token` is redefined with `=`; first definition at 24021:24053
     ,-[gp_eap.cddl:517:1]
 517 | Nested-Token = JSON-Selector
```

`gp_eap.cddl` is 304 lines long. There is no line 517. The rule is at
`rfc9711.cddl:213`, reached through `;# include rfc9711` at `gp_eap.cddl:15`, and
the line number is an offset into the merged text carrying the including file's
name. The byte range in the message body (`24021:24053`) is into the merged text
too.

A reader cannot act on this: the file named does not contain the rule, and the
line cited does not exist in it. The fix is to carry the module's identity and its
own line numbering through the merge, which would also give `tps_cbor_tui` and
`tps_cbor_ide` something to jump to — today both can only say "the span is in
another file" and name it (`tps_cbor_tui/src/app.rs:481`).

## B3 — `cose-tool` signs a zero-length payload without complaint

```
$ : > empty.bin
$ cose-tool sign1 sign --key attester_key_private.cbor --input empty.bin --output empty_token.cbor
$ echo $?
0
$ edn-tool decode empty_token.cbor
[h'a10126',{},h'',h'a719bfc3...']
```

A 73-byte, correctly signed `COSE_Sign1` over nothing at all. No attestation
claim is being made, but the signature says one is.

This is what makes the `--passthrough` pipeline dangerous, and the pipeline is the
form a user naturally reaches for:

```
$ cddl check-cbor --passthrough --rule Claims-Set schema.cddl bad.cbor \
  | cose-tool sign1 sign --key k.cbor --input /dev/stdin --output token.cbor
$ echo "$? ${PIPESTATUS[*]}"
0  1 0
```

The validation failed and wrote nothing; the signer signed the nothing; the
pipeline reported success. The whitepaper documents the `&&` form and warns
against the pipeline (§9, "One pipeline to avoid"), but prose is a weak guard.
The smaller and better fix is in `cose-tool`: refuse an empty payload unless
something like `--allow-empty-payload` is given. RFC 9052 permits a zero-length
payload, so refusing it outright would be wrong; refusing it *by default* is
right, because nobody signs an empty payload on purpose by accident.

## B4 — prose `check-cbor` output carries no position

A failing validation in prose:

```
mismatch at Claims-Set: expected map matching schema, got map of 3 keys
```

The same failure under `--json` carries a depth-ordered event list, each event
with the rule, the path to the item, its byte range in the CBOR *and* the byte
range of the CDDL that rejected it. The prose form is the default, so the
less useful of the two is what a first-time user meets. It should carry at least
the innermost event's CBOR offset and the schema line — the data is already
computed, and `tps_cbor_core`'s `Trace::pinpoints` already recovers it for the two
workbenches.

## B5 — `cbor-ide` answers no `--help` or `--version`

`tps_cbor_ide/src/main.rs:5095`, `paths_from_args`, maps every argument to a
`PathBuf`: there is no flag parsing, deliberately ("one positional list, no flags,
and a whole argument parser is a poor trade for that"). The consequence is that
`cbor-ide --help` opens the window and reports that it cannot open a file called
`--help`. Every other binary in the workspace answers `--help` and `--version` on
stdout and exits.

Two flags, handled before the GPUI application starts, would settle it without
taking on `clap`.

## B6 — the TUI jump scrolls to the row and marks no byte

`jump_to_selected_check_diagnostic` (`tps_cbor_tui/src/app.rs:481`) converts the
span's start to a row and sets `cbor_scroll` to it. The hex view then shows that
row at the top with no indication of which of the 24 bytes on it the diagnostic
was about. The offset is in hand at the point of the jump; the hex view needs a
"marked byte" the renderer can invert.

## B7 — `Keystore → Import Key...` is a dead end with no file dialog

`Ide::on_import_key` (`tps_cbor_ide/src/main.rs:2508`) calls `cx.prompt_for_paths`
and acts only on `Ok(Ok(Some(paths)))`. Where no XDG desktop portal is installed —
the state of a plain WSL2/X11 box, which is the only configuration this
application has been exercised on — the call yields nothing and the `else` of that
`if let` is silence: no dialog, no diagnostic, no status line. The user has no way
to tell the command apart from a hang.

`File → Open` reaches the same importer, so the capability is not lost; the defect
is that the failure is invisible. Report it in the diagnostics pane, naming the
alternative route.

## B8 — a top-level mismatch squiggles the whole document

When the start rule itself mismatches, `tps_cddl` reports one `CborMismatch`
spanning the whole document (this is by design and is recorded in
`tps_cbor_core/README.md`), and the IDE squiggles the EDN view from end to end,
which tells the reader nothing. `Trace::pinpoints` already recovers the member at
fault from the trace — `Trace::diagnostics` reports both — so the editor should
prefer the pinpoint for the squiggle and keep the document-wide span for the
summary row.

## B9 — `flat_tee_claims.edn` labels claim 252 as `dbgstat`

`examples/flat_tee_claims.edn:7` reads:

```
    / dbgstat - RFC9711 /   252 : 3,
```

RFC 9711 numbers `dbgstat` **263** — see `examples/rfc9711.cddl:175`,
`debug-status-label = JC< "dbgstat", 263 >`, in this repository. Either the key or
the label is wrong, and `flat_tee_claims_good.{edn,cbor}` carries the same 252
with the label stripped, so the error is in two files and invisible in one of
them.

It is invisible for a second reason: `Claims-Set` ends with a catch-all arm, so
252 is absorbed and the fixture passes — the fact that the "good" fixture is not
discriminating is already recorded in `tps_cbor_core/README.md`. Against a profile
without the catch-all the file is simply wrong:

```
$ cddl check-cbor --all-extensions --rule Claims-Set \
    whitepaper/examples/gp_eap_tee.cddl examples/flat_tee_claims_good.cbor
mismatch at Claims-Set: expected map matching schema, got map of 3 keys
```

The whitepaper's own examples were written fresh with 263 rather than copied from
this fixture.

## B10 — the trace rule column overpainted its neighbour (fixed)

A long rule name in the IDE's validation trace painted over the column beside it.
Fixed in `30b5ccdf`, "tps_cbor_ide: clip the trace rule column so a long name
cannot overpaint" (`tps_cbor_ide/src/main.rs:4765`). Kept here because it was
found in the same pass and because the screenshots in `whitepaper/figures/` were
taken after the fix.
