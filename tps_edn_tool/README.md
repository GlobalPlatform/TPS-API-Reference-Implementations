# tps_edn_tool

Provides `edn-tool`, a command line converter between CBOR extended diagnostic notation (EDN,
[RFC 8949 §8](https://www.rfc-editor.org/rfc/rfc8949.html#section-8)) and binary CBOR.

EDN is the textual rendering of a CBOR data item — `{1: "a", 2: [1, 2, 3]}` rather than nine
opaque bytes — so this tool is the usual way to inspect a CBOR artifact by eye, or to write one
by hand without hand-assembling the encoding.

The conversion itself is entirely `tps_minicbor`'s (`parse_edn` and
`Decoder::write_diagnostic_all_fmt`, built with its `edn`, `diagnostic` and `float` features);
this crate is a thin CLI over them.

## What is provided

- Binary
  - `edn-tool`, with two subcommands:
    - `encode [<file>]` — EDN text in, binary CBOR out.
    - `decode [<file>]` — binary CBOR in, EDN text out.
  - For both, `<file>` defaults to stdin when omitted, and output goes to stdout unless
    `-o`/`--output <file>` is given. Errors are reported on stderr with a non-zero exit status.
  - `--json` reports the conversion as one line of JSON instead of the document itself.

This crate has no library target.

## Usage

```bash
# Hand-write a CBOR data item
printf '{1: "a", 2: [1, 2, 3]}' > item.edn
edn-tool encode item.edn -o item.cbor

# Inspect an existing CBOR file
edn-tool decode item.cbor
# {1:"a",2:[1,2,3]}

# Both ends default to stdin/stdout, so the tool composes in a pipeline
printf '[1, 2, 3]' | edn-tool encode | edn-tool decode
# [1,2,3]
```

Note that `encode` and `decode` do not round-trip the *text* exactly: `decode` emits a
canonical rendering, so insignificant whitespace in the input is not preserved. The CBOR bytes
do round-trip.

## Machine-readable output

Without `--json` this tool's stdout *is* the converted document, which is what makes it
composable in a pipeline and also what leaves it unaddressable to a caller that wants to know
something *about* the conversion: there is nowhere to put a size, a path or a failure without
corrupting the payload. `--json` moves the payload inside a one-line envelope on stdout and
leaves stderr empty, so one line is read from one stream whatever happened. Exit codes are
unchanged: 0 on success, 1 on failure.

```bash
edn-tool --json decode item.cbor
# {"bytes":9,"command":"decode","edn":"{1:\"a\",2:[1,2,3]}","edn_bytes":17,
#  "input":"item.cbor","ok":true,"output":null}

edn-tool --json encode item.edn
# {"bytes":9,"cbor_hex":"a20161610283010203","command":"encode","edn_bytes":22,
#  "input":"item.edn","ok":true,"output":null}
```

Both directions report the document's size in *both* forms, which is the part worth having.
`../examples/large_uint_array.cbor` is 196,333 bytes of CBOR and 382,107 bytes of EDN — roughly
95,000 tokens of text — while the signed-claims example beside it is 349 and 698. Nothing about a
CBOR file says which of those two orders of magnitude a reader is about to receive, and until now
the only way to find out was to render it. Pass `-o` and the payload goes to the file while the
envelope carries the two sizes alone.

The payload field is whichever one has nowhere else to go: `cbor_hex` for `encode` and `edn` for
`decode`, each `null` when `-o` was given, in which case `output` names the file. `encode` never
puts binary on stdout under `--json`; the hex is compact and lowercase so that it can be fed
straight back in. The inline `edn` omits the trailing newline that the text output adds, since
that is a convention of a text stream rather than part of the notation — a file written with `-o`
is byte-identical with or without `--json`.

A failure is the same envelope with `ok: false` and an `error` object carrying a `message` for a
human and a `kind` to branch on: `io`, `edn-parse`, `cbor-decode` or `cbor-diagnostic`. An `io`
failure names the file it was about, which `std::fs` does not do — `decode a.cbor -o b.edn` could
otherwise report "No such file or directory" about either one.

## License

`tps_edn_tool` is MIT licensed.
