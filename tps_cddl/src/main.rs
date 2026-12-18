/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

use clap::{Parser, Subcommand};
use miette::{Diagnostic, GraphicalReportHandler, LabeledSpan, NamedSource, SourceSpan};
use pest::error::InputLocation;
use serde_json::{Value, json};

use tps_cddl::{
    Config, FeatureManifest,
    cbor_check::{
        CborMismatch, TraceEvent, TraceOutcome, check_cbor, check_cbor_traced, resolve_root,
    },
    error::{Diagnostic as CddlDiag, Level, ParseError},
    gen_decoder::gen_decoder,
    gen_encoder::gen_encoder,
    json_check::{JsonMismatch, check_json},
    lint::{Determinism, MapVerdict, lint_determinism},
    semantics::SEMANTICS,
    validator::{FeatureUsage, validate_with_config, validate_with_config_ex},
};
#[cfg(feature = "modules")]
use tps_cddl::{ModuleError, ModuleSearchPath, resolve_modules};
#[cfg(not(feature = "modules"))]
use tps_cddl::{lexer::lex, parser::build_cddl};

// ─── CLI definition ───────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "cddl",
    version,
    about = "IETF CDDL (RFC 8610) parser, validator, and code generator"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Enable RFC 9165 additional control operators
    #[arg(long, global = true)]
    rfc9165: bool,

    /// Enable RFC 9682 grammar corrections and additions
    #[arg(long, global = true)]
    rfc9682: bool,

    /// Enable all RFC extensions (equivalent to --rfc9165 --rfc9682)
    #[arg(long, global = true)]
    all_extensions: bool,

    /// Extra directory to search for `;# import`/`;# include` modules (repeatable)
    #[arg(long = "include-path", global = true, value_name = "DIR")]
    include_path: Vec<PathBuf>,

    /// Report one line of JSON on stdout instead of prose (overrides --quiet)
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Parse and validate a CDDL file
    Validate {
        /// CDDL file to validate
        file: PathBuf,

        /// Suppress all output; communicate only via exit code
        #[arg(short, long)]
        quiet: bool,

        /// Print the parsed AST to stdout after a successful parse
        #[arg(long)]
        dump_ast: bool,

        /// Print deduplicated `.feature` (RFC 9165 §4) usages found in the schema
        #[arg(long)]
        list_features: bool,
    },

    /// Check a CBOR file against a CDDL schema
    CheckCbor {
        /// CDDL schema file
        cddl_file: PathBuf,

        /// CBOR file to validate (default: read from stdin)
        cbor_file: Option<PathBuf>,

        /// Treat the CBOR file as ASCII hex (whitespace ignored)
        #[arg(long)]
        hex: bool,

        /// After successful validation write the CBOR bytes to stdout (for pipelines)
        #[arg(long)]
        passthrough: bool,

        /// CDDL rule to validate against (default: first rule in schema)
        #[arg(long)]
        rule: Option<String>,

        /// Suppress all output; communicate only via exit code
        #[arg(short, long)]
        quiet: bool,
    },

    /// Check a JSON file against a CDDL schema
    CheckJson {
        /// CDDL schema file
        cddl_file: PathBuf,

        /// JSON file to validate
        json_file: PathBuf,

        /// CDDL rule to validate against (default: first rule in schema)
        #[arg(long)]
        rule: Option<String>,

        /// Suppress all output; communicate only via exit code
        #[arg(short, long)]
        quiet: bool,
    },

    /// Generate a tps_minicbor CBOR decoder from a CDDL schema
    GenDecoder {
        /// CDDL schema file
        cddl_file: PathBuf,

        /// Only generate the decoder for this rule (and its dependencies)
        #[arg(long)]
        rule: Option<String>,

        /// Write generated code to this file instead of stdout
        #[arg(long, short)]
        output: Option<PathBuf>,

        /// JSON file resolving every `.feature` (RFC 9165 §4) name used by the
        /// schema to "enabled"/"disabled" (required only if the schema uses
        /// `.feature`)
        #[arg(long)]
        feature_manifest: Option<PathBuf>,

        /// Suppress all output on error; communicate only via exit code
        #[arg(short, long)]
        quiet: bool,
    },

    /// Generate a tps_minicbor CBOR encoder from a CDDL schema
    GenEncoder {
        /// CDDL schema file
        cddl_file: PathBuf,

        /// Only generate the encoder for this rule (and its dependencies)
        #[arg(long)]
        rule: Option<String>,

        /// Write generated code to this file instead of stdout
        #[arg(long, short)]
        output: Option<PathBuf>,

        /// JSON file resolving every `.feature` (RFC 9165 §4) name used by the
        /// schema to "enabled"/"disabled" (required only if the schema uses
        /// `.feature`)
        #[arg(long)]
        feature_manifest: Option<PathBuf>,

        /// Suppress all output on error; communicate only via exit code
        #[arg(short, long)]
        quiet: bool,
    },

    /// Report where a CDDL schema's drafting makes generated code less efficient
    ///
    /// Currently one family of lints: what each map costs a deterministic
    /// encoder (RFC 8949 section 4.2). Findings are advice about drafting, not
    /// errors in the schema, so they do not change the exit code. A schema with
    /// errors of its own is still rejected.
    Lint {
        /// CDDL schema file
        cddl_file: PathBuf,

        /// Report every map, including the ones with nothing wrong with them
        #[arg(long)]
        all: bool,

        /// Suppress all output; communicate only via exit code
        #[arg(short, long)]
        quiet: bool,
    },
}

// ─── Output form ──────────────────────────────────────────────────────────────

/// The subcommand names, as a caller typed them. Used as the `command` field of every envelope.
const VALIDATE: &str = "validate";
const CHECK_CBOR: &str = "check-cbor";
const CHECK_JSON: &str = "check-json";
const GEN_DECODER: &str = "gen-decoder";
const GEN_ENCODER: &str = "gen-encoder";
const LINT: &str = "lint";

/// How a run reports itself.
///
/// Replaces the `quiet: bool` each subcommand carried separately. Three states rather than two
/// independent flags, because `--json` and `--quiet` are not independent: JSON *is* the output, so
/// `--json --quiet` has to mean JSON. As a pair of bools that is an invariant every call site has
/// to remember; as one enum it cannot be expressed wrongly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    /// Prose on stdout, graphical diagnostics on stderr. The default.
    Human,
    /// Nothing on either stream; the exit code is the whole result.
    Quiet,
    /// One line of JSON on stdout, nothing on stderr.
    Json,
}

impl Output {
    fn new(json: bool, quiet: bool) -> Self {
        match (json, quiet) {
            (true, _) => Self::Json,
            (false, true) => Self::Quiet,
            (false, false) => Self::Human,
        }
    }

    fn is_human(self) -> bool {
        matches!(self, Self::Human)
    }

    fn is_json(self) -> bool {
        matches!(self, Self::Json)
    }
}

/// Writes one line of JSON to stdout.
///
/// One line, so that a caller reading a pipe can take a response without counting braces, and so
/// that several runs can be concatenated into a log that stays parseable a line at a time.
fn emit(value: Value) {
    println!("{value}");
}

/// Reports a tool failure in whichever form `out` calls for, and returns the exit code (always 1).
///
/// A failure goes to *stdout* under `--json`, with the successes: a caller reading one line from
/// the pipe finds the outcome in the same place either way, and the exit code still distinguishes
/// them. `kind` is a stable tag to branch on; `message` is the same text the prose path prints.
fn fail(out: Output, command: &str, kind: &str, message: impl fmt::Display) -> i32 {
    match out {
        Output::Human => eprintln!("error: {message}"),
        Output::Quiet => {}
        Output::Json => emit(json!({
            "command": command,
            "ok": false,
            "error": { "kind": kind, "message": message.to_string() },
        })),
    }
    1
}

/// A schema that would not parse, as a JSON envelope.
///
/// Carries the span the graphical render would have underlined, which is the part a caller cannot
/// recover from the message text.
fn fail_parse(command: &str, file: &str, message: String, span: (usize, usize)) -> i32 {
    emit(json!({
        "command": command,
        "ok": false,
        "error": {
            "kind": "cddl-parse",
            "message": message,
            "file": file,
            // Zero-length when pest reported a position rather than a range.
            "span": { "start": span.0, "end": span.0 + span.1 },
        },
    }));
    1
}

/// Diagnostics as structured records, in place of the graphical render.
///
/// `span` is `null` for a zero-width span at offset 0, which is what a value literal with no
/// recorded span produces. The graphical path skips the label in exactly that case
/// (`SemanticReport::labels`); emitting `{"start":0,"end":0}` would instead point a caller at the
/// first byte of the schema as though that were the location.
fn diagnostics_json(diags: &[CddlDiag], source: &str) -> Value {
    Value::Array(
        diags
            .iter()
            .map(|d| {
                let located = d.span.start != 0 || d.span.end != 0;
                let (line, column) = tps_cddl::ast::offset_to_line_col(source, d.span.start);
                json!({
                    "level": match d.level {
                        Level::Error => "error",
                        Level::Warning => "warning",
                    },
                    "message": d.message,
                    "span": located.then(|| json!({
                        "start": d.span.start,
                        "end": d.span.end,
                        "line": line,
                        "column": column,
                    })),
                })
            })
            .collect(),
    )
}

/// The three fields both mismatch types carry.
///
/// `CborMismatch` and `JsonMismatch` are separate types of identical shape, one per engine. A trait
/// rather than a second copy of the reporting, so the two subcommands cannot drift apart.
trait Mismatch {
    fn path(&self) -> &str;
    fn expected(&self) -> &str;
    fn got(&self) -> &str;
}

impl Mismatch for CborMismatch {
    fn path(&self) -> &str {
        &self.path
    }
    fn expected(&self) -> &str {
        &self.expected
    }
    fn got(&self) -> &str {
        &self.got
    }
}

impl Mismatch for JsonMismatch {
    fn path(&self) -> &str {
        &self.path
    }
    fn expected(&self) -> &str {
        &self.expected
    }
    fn got(&self) -> &str {
        &self.got
    }
}

/// Mismatches as structured records.
///
/// `path` is reported exactly as the engine produced it, including the empty string for the root.
/// The prose path substitutes `<root>` to read better, which a caller comparing paths against a
/// schema would have to undo.
fn mismatches_json(mismatches: &[impl Mismatch]) -> Value {
    Value::Array(
        mismatches
            .iter()
            .map(|m| {
                json!({
                    "path": m.path(),
                    "expected": m.expected(),
                    "got": m.got(),
                })
            })
            .collect(),
    )
}

/// Reports mismatches as prose on stderr.
fn report_mismatches(mismatches: &[impl Mismatch]) {
    for m in mismatches {
        let path = if m.path().is_empty() {
            "<root>"
        } else {
            m.path()
        };
        eprintln!(
            "mismatch at {path}: expected {}, got {}",
            m.expected(),
            m.got()
        );
    }
}

/// How many failing trace events a response carries.
///
/// A trace records every attempt, and a schema with choices fails many of them on the way to a
/// match that succeeds: the log is proportional to the schema and the document, not to the problem.
/// A caller wants the most specific few, and pays for the rest by the token.
const MAX_FAILURES: usize = 32;

/// The failing events of a trace, deepest first, bounded by [`MAX_FAILURES`].
///
/// Depth first rather than traversal order because depth is specificity: the outermost failure is
/// almost always the root rule reporting only that something beneath it did not match, and the
/// deepest ones name the actual byte range. The sort is stable, so events at equal depth keep
/// traversal order.
///
/// Note what this is *not*: these are raw failing attempts, not `tps_cbor_core`'s pinpoints, which
/// additionally require an unbroken chain of failing parents. A rule can appear here because a
/// choice it sits inside was tried and abandoned, and the choice that was finally taken matched.
fn failures_json(trace: &[TraceEvent]) -> Value {
    let mut failures: Vec<&TraceEvent> = trace
        .iter()
        .filter(|e| matches!(e.outcome, TraceOutcome::Fail))
        .collect();
    failures.sort_by_key(|e| std::cmp::Reverse(e.depth));
    let shown = failures.len().min(MAX_FAILURES);

    json!({
        "total": failures.len(),
        "shown": shown,
        "events": failures[..shown]
            .iter()
            .map(|e| json!({
                "rule": e.rule_name,
                "path": e.path,
                "depth": e.depth,
                // Absolute byte range in the CBOR input: the one thing a caller cannot work out
                // for itself, and the reason this subcommand needed a machine-readable form.
                "cbor": e.cbor_span.as_ref().map(|s| json!({"start": s.start, "end": s.end})),
                "cddl": e.span.as_ref().map(|s| json!({"start": s.start, "end": s.end})),
            }))
            .collect::<Vec<_>>(),
    })
}

/// The rule the check started from, and how it was chosen.
///
/// `name` is `null` when [`resolve_root`] found none: either `rule` names a rule the schema does
/// not define, or the schema defines none at all. Both make the check fail, and the mismatch says
/// which. `defaulted` records that the start rule was the first in document order rather than one
/// the caller chose, which is otherwise invisible.
fn start_rule_json(cddl: &tps_cddl::Cddl, rule: Option<&str>) -> Value {
    json!({
        "name": resolve_root(cddl, rule),
        "requested": rule,
        "defaulted": rule.is_none(),
    })
}

/// Groups `.feature` usages by name, deduplicating details.
fn group_features(features: &[FeatureUsage]) -> Vec<(String, Vec<String>)> {
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    for usage in features {
        match grouped.iter_mut().find(|(name, _)| name == &usage.name) {
            Some((_, details)) => {
                if let Some(detail) = &usage.detail
                    && !details.contains(detail)
                {
                    details.push(detail.clone());
                }
            }
            None => grouped.push((
                usage.name.clone(),
                usage.detail.clone().into_iter().collect(),
            )),
        }
    }
    grouped
}

/// `.feature` usages as structured records.
fn features_json(features: &[FeatureUsage]) -> Value {
    Value::Array(
        group_features(features)
            .into_iter()
            .map(|(name, details)| json!({ "name": name, "details": details }))
            .collect(),
    )
}

// ─── Entry point ──────────────────────────────────────────────────────────────

fn main() {
    let cli = Cli::parse();
    let include_path = cli.include_path.clone();
    // One Config for the run. It was five identical copies, one per arm.
    let config = Config {
        rfc9165: cli.rfc9165 || cli.all_extensions,
        rfc9682: cli.rfc9682 || cli.all_extensions,
    };
    let exit_code = match cli.command {
        Command::Validate {
            file,
            quiet,
            dump_ast,
            list_features,
        } => {
            let out = Output::new(cli.json, quiet);
            if out.is_json() && dump_ast {
                // The dump is an unbounded `{:#?}` of the AST. Its shape is a debug
                // representation, not an interface, and it would land in the middle of the
                // response on the same stream.
                fail(
                    out,
                    VALIDATE,
                    "invalid-arguments",
                    "--json cannot be combined with --dump-ast",
                )
            } else {
                run_validate(file, out, dump_ast, list_features, config, &include_path)
            }
        }
        Command::CheckCbor {
            cddl_file,
            cbor_file,
            hex,
            passthrough,
            rule,
            quiet,
        } => {
            let out = Output::new(cli.json, quiet);
            if out.is_json() && passthrough {
                // `--passthrough` writes the CBOR itself to stdout, which is where the response
                // goes. One of the two would have to be corrupted.
                fail(
                    out,
                    CHECK_CBOR,
                    "invalid-arguments",
                    "--json cannot be combined with --passthrough, which writes binary to stdout",
                )
            } else {
                run_check_cbor(
                    cddl_file,
                    cbor_file,
                    hex,
                    passthrough,
                    rule.as_deref(),
                    out,
                    config,
                    &include_path,
                )
            }
        }
        Command::CheckJson {
            cddl_file,
            json_file,
            rule,
            quiet,
        } => run_check_json(
            cddl_file,
            json_file,
            rule.as_deref(),
            Output::new(cli.json, quiet),
            config,
            &include_path,
        ),
        Command::GenDecoder {
            cddl_file,
            rule,
            output,
            feature_manifest,
            quiet,
        } => {
            let out = Output::new(cli.json, quiet);
            match require_output(out, GEN_DECODER, output) {
                Err(code) => code,
                Ok(output) => run_gen_decoder(
                    cddl_file,
                    rule.as_deref(),
                    output,
                    feature_manifest,
                    out,
                    config,
                    &include_path,
                ),
            }
        }
        Command::GenEncoder {
            cddl_file,
            rule,
            output,
            feature_manifest,
            quiet,
        } => {
            let out = Output::new(cli.json, quiet);
            match require_output(out, GEN_ENCODER, output) {
                Err(code) => code,
                Ok(output) => run_gen_encoder(
                    cddl_file,
                    rule.as_deref(),
                    output,
                    feature_manifest,
                    out,
                    config,
                    &include_path,
                ),
            }
        }
        Command::Lint {
            cddl_file,
            all,
            quiet,
        } => run_lint(
            cddl_file,
            all,
            Output::new(cli.json, quiet),
            config,
            &include_path,
        ),
    };
    std::process::exit(exit_code);
}

/// Refuses a `--json` generate run that has nowhere to put the generated code.
///
/// Without `--output` the generators print the whole module to stdout, which under `--json` is the
/// response stream. Required rather than inlined into the response: generated code is unbounded,
/// and a caller asking for a summary should not be handed a few thousand lines of Rust it did not
/// ask for. The summary says where the file is.
fn require_output(
    out: Output,
    command: &str,
    output: Option<PathBuf>,
) -> Result<Option<PathBuf>, i32> {
    if out.is_json() && output.is_none() {
        return Err(fail(
            out,
            command,
            "invalid-arguments",
            "--json requires --output: generated code is not written to stdout in JSON mode",
        ));
    }
    Ok(output)
}

// ─── Shared CDDL loading (handles module resolution when enabled) ────────────

/// Errors that can occur while loading a top-level CDDL file, whether or not
/// module resolution (`;# import`/`;# include`) is compiled in.
enum LoadCddlError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[cfg(not(feature = "modules"))]
    Parse {
        path: PathBuf,
        source: ParseError,
        text: String,
    },
    #[cfg(feature = "modules")]
    Module(ModuleError),
}

#[cfg(feature = "modules")]
fn load_cddl_file(
    path: &Path,
    include_dirs: &[PathBuf],
) -> Result<(String, tps_cddl::Cddl, Vec<CddlDiag>), LoadCddlError> {
    let search =
        ModuleSearchPath::from_env_and_cwd(include_dirs).map_err(|e| LoadCddlError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
    let resolution = resolve_modules(path, &search).map_err(LoadCddlError::Module)?;
    Ok((resolution.source, resolution.cddl, resolution.warnings))
}

#[cfg(not(feature = "modules"))]
fn load_cddl_file(
    path: &Path,
    _include_dirs: &[PathBuf],
) -> Result<(String, tps_cddl::Cddl, Vec<CddlDiag>), LoadCddlError> {
    let source = fs::read_to_string(path).map_err(|e| LoadCddlError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    let pairs = lex(&source).map_err(|e| LoadCddlError::Parse {
        path: path.to_path_buf(),
        source: e,
        text: source.clone(),
    })?;
    let cddl_ast = build_cddl(pairs).map_err(|e| LoadCddlError::Parse {
        path: path.to_path_buf(),
        source: e,
        text: source.clone(),
    })?;
    Ok((source, cddl_ast, Vec::new()))
}

/// The (start, length) of a parse error's location, in source bytes.
fn parse_span(source: &ParseError) -> (usize, usize) {
    match *source.location() {
        InputLocation::Pos(p) => (p, 0),
        InputLocation::Span((s, end)) => (s, end.saturating_sub(s)),
    }
}

/// Reports a [`LoadCddlError`] in whichever form `out` calls for, and returns the exit code
/// (always 1).
fn render_load_error(err: LoadCddlError, out: Output, command: &str) -> i32 {
    match err {
        LoadCddlError::Io { path, source } => fail(
            out,
            command,
            "io",
            format!("cannot read {}: {source}", path.display()),
        ),
        #[cfg(not(feature = "modules"))]
        LoadCddlError::Parse { path, source, text } => {
            let filename = path.to_string_lossy().into_owned();
            let span = parse_span(&source);
            if out.is_json() {
                return fail_parse(command, &filename, source.message(), span);
            }
            let report = ParseReport {
                message: source.message(),
                src: NamedSource::new(&filename, text),
                span,
            };
            render(&report, out);
            1
        }
        #[cfg(feature = "modules")]
        LoadCddlError::Module(err) => {
            // Best effort: a parse failure inside a module file gets the same treatment as a
            // top-level one. Everything else (not found / ambiguous / circular / undefined `from`
            // name) is reported via `ModuleError`'s `Display` impl.
            if let ModuleError::Parse { path, source } = &err {
                let filename = path.to_string_lossy().into_owned();
                let span = parse_span(source);
                if out.is_json() {
                    return fail_parse(command, &filename, source.message(), span);
                }
                if let Ok(text) = fs::read_to_string(path) {
                    let report = ParseReport {
                        message: source.message(),
                        src: NamedSource::new(&filename, text),
                        span,
                    };
                    render(&report, out);
                    return 1;
                }
            }
            fail(out, command, "module", err)
        }
    }
}

/// Renders semantic diagnostics graphically on stderr.
fn render_semantic(diags: &[CddlDiag], source: &str, filename: &str) {
    let handler = GraphicalReportHandler::new();
    for diag in diags {
        let report = SemanticReport {
            diag,
            src: NamedSource::new(filename, source.to_owned()),
        };
        let mut buf = String::new();
        handler.render_report(&mut buf, &report).unwrap_or(());
        eprintln!("{buf}");
    }
}

/// Rejects a schema that has errors of its own, before anything is checked against it.
///
/// `Some(code)` to return it, `None` to carry on. Warnings are reported alongside the errors, as
/// the four subcommands that did this inline all did. It was four copies of the same sixteen
/// lines, and adding the JSON form would have made it eight.
fn reject_bad_schema(
    diags: &[CddlDiag],
    source: &str,
    filename: &str,
    out: Output,
    command: &str,
) -> Option<i32> {
    if !diags.iter().any(|d| d.level == Level::Error) {
        return None;
    }
    match out {
        Output::Human => render_semantic(diags, source, filename),
        Output::Quiet => {}
        Output::Json => emit(json!({
            "command": command,
            "ok": false,
            "error": {
                "kind": "invalid-schema",
                "message": "the CDDL schema has errors of its own",
            },
            "schema": filename,
            "diagnostics": diagnostics_json(diags, source),
        })),
    }
    Some(1)
}

// ─── validate subcommand ──────────────────────────────────────────────────────

fn run_validate(
    file: PathBuf,
    out: Output,
    dump_ast: bool,
    list_features: bool,
    config: Config,
    include_path: &[PathBuf],
) -> i32 {
    let (source, cddl_ast, module_warnings) = match load_cddl_file(&file, include_path) {
        Ok(v) => v,
        Err(e) => return render_load_error(e, out, VALIDATE),
    };

    let filename = file.to_string_lossy().into_owned();

    if dump_ast {
        println!("{cddl_ast:#?}");
    }

    // ── Semantic validation ───────────────────────────────────────────────────
    let (mut diags, features) = validate_with_config_ex(&cddl_ast, &config);
    diags.extend(module_warnings);

    let has_errors = diags.iter().any(|d| d.level == Level::Error);

    if out.is_json() {
        emit(json!({
            "command": VALIDATE,
            // `ok` is whether the run got as far as a verdict; `valid` is the verdict. A schema
            // that does not parse is `ok: false` with no `valid` at all, because there was nothing
            // to form a verdict about.
            "ok": true,
            "valid": !has_errors,
            "file": filename,
            "diagnostics": diagnostics_json(&diags, &source),
            // Collected only on request, since that is what `--list-features` is for. `null`
            // rather than absent, so the key set does not depend on the flags.
            "features": if list_features {
                features_json(&features)
            } else {
                Value::Null
            },
        }));
        return if has_errors { 1 } else { 0 };
    }

    if out.is_human() {
        render_semantic(&diags, &source, &filename);
    }

    if list_features {
        let grouped = group_features(&features);
        if grouped.is_empty() {
            println!("features used: none");
        } else {
            println!("features used:");
            for (name, details) in &grouped {
                if details.is_empty() {
                    println!("  {name}");
                } else {
                    println!("  {name} ({})", details.join(", "));
                }
            }
        }
    }

    if out.is_human() && !has_errors && diags.is_empty() {
        println!("{filename}: ok");
    }

    if has_errors { 1 } else { 0 }
}

// ─── check-cbor subcommand ────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn run_check_cbor(
    cddl_file: PathBuf,
    cbor_file: Option<PathBuf>,
    is_hex: bool,
    passthrough: bool,
    rule: Option<&str>,
    out: Output,
    config: Config,
    include_path: &[PathBuf],
) -> i32 {
    let (cddl_src, cddl_ast, _module_warnings) = match load_cddl_file(&cddl_file, include_path) {
        Ok(v) => v,
        Err(e) => return render_load_error(e, out, CHECK_CBOR),
    };
    let cddl_filename = cddl_file.to_string_lossy().into_owned();

    // Check schema itself is valid.
    let schema_diags = validate_with_config(&cddl_ast, &config);
    if let Some(code) = reject_bad_schema(&schema_diags, &cddl_src, &cddl_filename, out, CHECK_CBOR)
    {
        return code;
    }

    // ── Read CBOR bytes ───────────────────────────────────────────────────────
    let cbor_filename = cbor_file.as_ref().map_or_else(
        || "<stdin>".to_owned(),
        |p| p.to_string_lossy().into_owned(),
    );
    let raw: Vec<u8> = match cbor_file {
        Some(ref p) => match fs::read(p) {
            Ok(b) => b,
            Err(e) => {
                return fail(
                    out,
                    CHECK_CBOR,
                    "io",
                    format!("cannot read {}: {e}", p.display()),
                );
            }
        },
        None => {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Err(e) = std::io::stdin().read_to_end(&mut buf) {
                return fail(out, CHECK_CBOR, "io", format!("cannot read stdin: {e}"));
            }
            buf
        }
    };

    let cbor_bytes = if is_hex {
        match decode_hex(&raw) {
            Ok(b) => b,
            Err(e) => {
                return fail(
                    out,
                    CHECK_CBOR,
                    "invalid-hex",
                    format!("invalid hex in {cbor_filename}: {e}"),
                );
            }
        }
    } else {
        raw
    };

    // ── Run CBOR check ────────────────────────────────────────────────────────
    // The traced variant only under `--json`: it is the same match with the attempt log kept, and
    // the log is the one thing the prose output has nowhere to put.
    let checked = if out.is_json() {
        check_cbor_traced(&cbor_bytes, &cddl_ast, rule, &config)
    } else {
        check_cbor(&cbor_bytes, &cddl_ast, rule, &config).map(|m| (m, Vec::new()))
    };
    let (mismatches, trace) = match checked {
        Ok(v) => v,
        // Reached when the input is not well-formed CBOR, so the match never started. Was the one
        // error report in this file that printed even under `--quiet`.
        Err(e) => return fail(out, CHECK_CBOR, "cbor-decode", e),
    };

    if out.is_json() {
        emit(json!({
            "command": CHECK_CBOR,
            "ok": true,
            "valid": mismatches.is_empty(),
            "schema": cddl_filename,
            "input": cbor_filename,
            "bytes": cbor_bytes.len(),
            "start_rule": start_rule_json(&cddl_ast, rule),
            "mismatches": mismatches_json(&mismatches),
            "failures": failures_json(&trace),
            // What this engine means by "matches", reported with every verdict. RFC 8610 does not
            // settle the questions in the block, and this engine commits to one reading of each --
            // so a verdict without the reading behind it invites exactly the over-trust the block
            // exists to prevent. The `divergences` array is empty now that all twelve recorded
            // defects are fixed, which is why the block is still worth reporting: an empty array
            // is a claim, and omitting it would not be.
            "semantics": SEMANTICS.to_json(),
        }));
        return if mismatches.is_empty() { 0 } else { 1 };
    }

    if out.is_human() {
        report_mismatches(&mismatches);
    }

    if mismatches.is_empty() {
        if passthrough {
            use std::io::Write;
            if let Err(e) = std::io::stdout().write_all(&cbor_bytes) {
                return fail(
                    out,
                    CHECK_CBOR,
                    "io",
                    format!("cannot write to stdout: {e}"),
                );
            }
        } else if out.is_human() {
            println!("{cbor_filename}: ok");
        }
        0
    } else {
        1
    }
}

// ─── check-json subcommand ────────────────────────────────────────────────────

fn run_check_json(
    cddl_file: PathBuf,
    json_file: PathBuf,
    rule: Option<&str>,
    out: Output,
    config: Config,
    include_path: &[PathBuf],
) -> i32 {
    let (cddl_src, cddl_ast, _module_warnings) = match load_cddl_file(&cddl_file, include_path) {
        Ok(v) => v,
        Err(e) => return render_load_error(e, out, CHECK_JSON),
    };
    let cddl_filename = cddl_file.to_string_lossy().into_owned();

    let schema_diags = validate_with_config(&cddl_ast, &config);
    if let Some(code) = reject_bad_schema(&schema_diags, &cddl_src, &cddl_filename, out, CHECK_JSON)
    {
        return code;
    }

    // ── Read JSON bytes ───────────────────────────────────────────────────────
    let json_filename = json_file.to_string_lossy().into_owned();
    let json_bytes = match fs::read(&json_file) {
        Ok(b) => b,
        Err(e) => {
            return fail(
                out,
                CHECK_JSON,
                "io",
                format!("cannot read {}: {e}", json_file.display()),
            );
        }
    };

    // ── Run JSON check ────────────────────────────────────────────────────────
    let mismatches = match check_json(&json_bytes, &cddl_ast, rule, &config) {
        Ok(m) => m,
        Err(e) => {
            return fail(
                out,
                CHECK_JSON,
                "invalid-json",
                format!("invalid JSON in {json_filename}: {e}"),
            );
        }
    };

    if out.is_json() {
        emit(json!({
            "command": CHECK_JSON,
            "ok": true,
            "valid": mismatches.is_empty(),
            "schema": cddl_filename,
            "input": json_filename,
            "bytes": json_bytes.len(),
            "start_rule": start_rule_json(&cddl_ast, rule),
            "mismatches": mismatches_json(&mismatches),
            // Deliberately null, and not the block `check-cbor` reports. `SEMANTICS` describes
            // `tps_cddl::cbor_check`; `json_check` is a separate matcher whose reading of the same
            // undetermined questions nobody has established. Attaching the CBOR engine's
            // description to a JSON verdict would be a claim about code it was not read from.
            "semantics": Value::Null,
        }));
        return if mismatches.is_empty() { 0 } else { 1 };
    }

    if out.is_human() {
        report_mismatches(&mismatches);
    }

    if mismatches.is_empty() {
        if out.is_human() {
            println!("{json_filename}: ok");
        }
        0
    } else {
        1
    }
}

// ─── gen-decoder subcommand ───────────────────────────────────────────────────

fn run_gen_decoder(
    cddl_file: PathBuf,
    rule: Option<&str>,
    output: Option<PathBuf>,
    feature_manifest: Option<PathBuf>,
    out: Output,
    config: Config,
    include_path: &[PathBuf],
) -> i32 {
    let (cddl_src, cddl_ast, _module_warnings) = match load_cddl_file(&cddl_file, include_path) {
        Ok(v) => v,
        Err(e) => return render_load_error(e, out, GEN_DECODER),
    };
    let cddl_filename = cddl_file.to_string_lossy().into_owned();

    let schema_diags = validate_with_config(&cddl_ast, &config);
    if let Some(code) =
        reject_bad_schema(&schema_diags, &cddl_src, &cddl_filename, out, GEN_DECODER)
    {
        return code;
    }

    let manifest = match load_feature_manifest(feature_manifest.as_deref()) {
        Ok(m) => m,
        Err(e) => return fail(out, GEN_DECODER, "feature-manifest", e),
    };

    // ── Generate ──────────────────────────────────────────────────────────────
    let generated = match gen_decoder(&cddl_ast, rule, &config, &manifest) {
        Ok(code) => code,
        Err(e) => return fail(out, GEN_DECODER, "codegen", e),
    };

    match output {
        Some(path) => {
            if let Err(e) = fs::write(&path, &generated) {
                return fail(
                    out,
                    GEN_DECODER,
                    "io",
                    format!("cannot write {}: {e}", path.display()),
                );
            }
            if out.is_json() {
                emit(json!({
                    "command": GEN_DECODER,
                    "ok": true,
                    "schema": cddl_filename,
                    "output": path.to_string_lossy(),
                    "bytes": generated.len(),
                    // The rule as requested. `null` means no `--rule`, which generates a decoder for
                    // every rule in the schema rather than for a default one.
                    "rule": rule,
                }));
            }
        }
        // `require_output` has already refused this combination under `--json`.
        None => {
            print!("{generated}");
        }
    }
    0
}

// ─── gen-encoder subcommand ───────────────────────────────────────────────────

fn run_gen_encoder(
    cddl_file: PathBuf,
    rule: Option<&str>,
    output: Option<PathBuf>,
    feature_manifest: Option<PathBuf>,
    out: Output,
    config: Config,
    include_path: &[PathBuf],
) -> i32 {
    let (cddl_src, cddl_ast, _module_warnings) = match load_cddl_file(&cddl_file, include_path) {
        Ok(v) => v,
        Err(e) => return render_load_error(e, out, GEN_ENCODER),
    };
    let cddl_filename = cddl_file.to_string_lossy().into_owned();

    let schema_diags = validate_with_config(&cddl_ast, &config);
    if let Some(code) =
        reject_bad_schema(&schema_diags, &cddl_src, &cddl_filename, out, GEN_ENCODER)
    {
        return code;
    }

    let manifest = match load_feature_manifest(feature_manifest.as_deref()) {
        Ok(m) => m,
        Err(e) => return fail(out, GEN_ENCODER, "feature-manifest", e),
    };

    // ── Generate ──────────────────────────────────────────────────────────────
    let generated = match gen_encoder(&cddl_ast, rule, &config, &manifest) {
        Ok(code) => code,
        Err(e) => return fail(out, GEN_ENCODER, "codegen", e),
    };

    match output {
        Some(path) => {
            if let Err(e) = fs::write(&path, &generated) {
                return fail(
                    out,
                    GEN_ENCODER,
                    "io",
                    format!("cannot write {}: {e}", path.display()),
                );
            }
            if out.is_json() {
                emit(json!({
                    "command": GEN_ENCODER,
                    "ok": true,
                    "schema": cddl_filename,
                    "output": path.to_string_lossy(),
                    "bytes": generated.len(),
                    // The rule as requested. `null` means no `--rule`, which generates an encoder for
                    // every rule in the schema rather than for a default one.
                    "rule": rule,
                }));
            }
        }
        // `require_output` has already refused this combination under `--json`.
        None => {
            print!("{generated}");
        }
    }
    0
}

// ─── lint subcommand ──────────────────────────────────────────────────────────

fn run_lint(
    cddl_file: PathBuf,
    all: bool,
    out: Output,
    config: Config,
    include_path: &[PathBuf],
) -> i32 {
    let (cddl_src, cddl_ast, _module_warnings) = match load_cddl_file(&cddl_file, include_path) {
        Ok(v) => v,
        Err(e) => return render_load_error(e, out, LINT),
    };
    let cddl_filename = cddl_file.to_string_lossy().into_owned();

    let schema_diags = validate_with_config(&cddl_ast, &config);
    if let Some(code) = reject_bad_schema(&schema_diags, &cddl_src, &cddl_filename, out, LINT) {
        return code;
    }

    let verdicts = lint_determinism(&cddl_ast);
    let findings = verdicts
        .iter()
        .filter(|v| v.determinism.is_finding())
        .count();
    // `Ord` on `Determinism` runs best to worst, so the maximum is the schema's
    // worst case — the one number a caller gating on this would branch on.
    let worst = verdicts
        .iter()
        .map(|v| v.determinism)
        .max()
        .unwrap_or(Determinism::Clean);

    match out {
        Output::Quiet => {}
        Output::Json => emit(json!({
            "command": LINT,
            "ok": true,
            "schema": cddl_filename,
            "determinism": {
                "maps": verdicts.len(),
                "findings": findings,
                "worst": worst.tag(),
                "reports": verdicts
                    .iter()
                    .filter(|v| all || v.determinism.is_finding())
                    .map(|v| verdict_json(v, &cddl_src))
                    .collect::<Vec<_>>(),
            },
        })),
        Output::Human => report_verdicts(&verdicts, all, &cddl_src, &cddl_filename),
    }
    0
}

fn verdict_json(verdict: &MapVerdict, source: &str) -> Value {
    let (line, column) = tps_cddl::ast::offset_to_line_col(source, verdict.span.start);
    json!({
        "rule": verdict.rule,
        "verdict": verdict.determinism.tag(),
        "summary": verdict.determinism.summary(),
        "remedy": verdict.determinism.remedy(),
        "keys": {
            "literal": verdict.literal_keys,
            "runtime": verdict.runtime_keys,
            "pass_through_values": verdict.pass_through_values,
        },
        "span": {
            "start": verdict.span.start,
            "end": verdict.span.end,
            "line": line,
            "column": column,
        },
    })
}

/// Prose form. Lint output goes to stdout, not to the graphical diagnostic
/// channel on stderr: these are not errors, and one of them is good news.
fn report_verdicts(verdicts: &[MapVerdict], all: bool, source: &str, filename: &str) {
    if verdicts.is_empty() {
        println!("{filename}: no maps to lint");
        return;
    }
    for verdict in verdicts {
        if !all && !verdict.determinism.is_finding() {
            continue;
        }
        let (line, column) = tps_cddl::ast::offset_to_line_col(source, verdict.span.start);
        println!(
            "{filename}:{line}:{column}: {} in `{}`: {}",
            verdict.determinism.tag(),
            verdict.rule,
            verdict.determinism.summary()
        );
        if let Some(remedy) = verdict.determinism.remedy() {
            println!("    remedy: {remedy}");
        }
    }
    let findings = verdicts
        .iter()
        .filter(|v| v.determinism.is_finding())
        .count();
    let maps = verdicts.len();
    if findings == 0 {
        println!(
            "{filename}: {maps} map{} checked, all with zero-cost deterministic encoding",
            plural(maps)
        );
    } else {
        println!(
            "{filename}: {maps} map{} checked, {findings} with something to say{}",
            plural(maps),
            if all || maps == findings {
                ""
            } else {
                " (rerun with --all to see the rest)"
            }
        );
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Loads a `--feature-manifest` file, or an empty manifest if none was given
/// (schemas with no `.feature` usage don't need one).
fn load_feature_manifest(path: Option<&Path>) -> Result<FeatureManifest, String> {
    match path {
        None => Ok(FeatureManifest::from_json("{}").expect("empty manifest is valid JSON")),
        Some(path) => {
            let text = fs::read_to_string(path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            FeatureManifest::from_json(&text).map_err(|e| format!("{}: {e}", path.display()))
        }
    }
}

// ─── Miette diagnostic wrappers ───────────────────────────────────────────────

/// Wraps a semantic [`CddlDiag`] for rendering via miette.
struct SemanticReport<'s> {
    diag: &'s CddlDiag,
    src: NamedSource<String>,
}

impl fmt::Display for SemanticReport<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diag.message)
    }
}

impl fmt::Debug for SemanticReport<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.diag.message)
    }
}

impl std::error::Error for SemanticReport<'_> {}

impl Diagnostic for SemanticReport<'_> {
    fn severity(&self) -> Option<miette::Severity> {
        Some(match self.diag.level {
            Level::Error => miette::Severity::Error,
            Level::Warning => miette::Severity::Warning,
        })
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        Some(&self.src)
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        let start = self.diag.span.start;
        let len = self.diag.span.end.saturating_sub(start);
        // Skip zero-width spans at position 0 (value literals with no stored span).
        if start == 0 && len == 0 {
            return None;
        }
        Some(Box::new(std::iter::once(LabeledSpan::at(
            SourceSpan::new(start.into(), len),
            match self.diag.level {
                Level::Error => "error here",
                Level::Warning => "warning here",
            },
        ))))
    }
}

/// Wraps a pest parse error for rendering via miette.
struct ParseReport {
    message: String,
    src: NamedSource<String>,
    span: (usize, usize), // (start, len)
}

impl fmt::Display for ParseReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl fmt::Debug for ParseReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ParseReport {}

impl Diagnostic for ParseReport {
    fn severity(&self) -> Option<miette::Severity> {
        Some(miette::Severity::Error)
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        Some(&self.src)
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        let (start, len) = self.span;
        Some(Box::new(std::iter::once(LabeledSpan::at(
            SourceSpan::new(start.into(), len.max(1)),
            "unexpected input",
        ))))
    }
}

fn render(diag: &dyn Diagnostic, out: Output) {
    if !out.is_human() {
        return;
    }
    let mut buf = String::new();
    GraphicalReportHandler::new()
        .render_report(&mut buf, diag)
        .unwrap_or(());
    eprintln!("{buf}");
}

/// Decode ASCII hex bytes (whitespace stripped) into raw bytes.
fn decode_hex(input: &[u8]) -> Result<Vec<u8>, String> {
    let digits: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    // `% 2 != 0` rather than `!digits.len().is_multiple_of(2)`: the latter is stable
    // only since Rust 1.87 and this crate declares `rust-version = "1.85"`, so the
    // crate did not build on its own declared MSRV.
    if digits.len() % 2 != 0 {
        return Err(format!("odd number of hex digits ({})", digits.len()));
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    for pair in digits.chunks(2) {
        let hi = hex_digit(pair[0]).map_err(|c| format!("invalid hex character: {c:?}"))?;
        let lo = hex_digit(pair[1]).map_err(|c| format!("invalid hex character: {c:?}"))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_digit(b: u8) -> Result<u8, char> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(b as char),
    }
}
