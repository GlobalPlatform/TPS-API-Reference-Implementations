/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

use crate::error::CliError;

/// Attach `path` to an I/O failure.
///
/// `std::fs` reports the `errno` text and nothing else, so a command with both an input and an
/// output -- all four of the COSE operations -- could otherwise say "No such file or directory"
/// about either one, or about the key file, with no way to tell which.
pub fn at(path: &Path, e: io::Error) -> CliError {
    CliError::Io(io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Read all bytes from `path`, naming it on failure.
pub fn read_file(path: &Path) -> Result<Vec<u8>, CliError> {
    fs::read(path).map_err(|e| at(path, e))
}

/// Read all bytes from a file path, or from stdin if `path` is `None`.
pub fn read_input(path: Option<&Path>) -> Result<Vec<u8>, CliError> {
    match path {
        Some(p) => read_file(p),
        None => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf)?;
            Ok(buf)
        }
    }
}

/// Write bytes to a file path, or to stdout if `path` is `None`.
pub fn write_output(path: Option<&Path>, data: &[u8]) -> Result<(), CliError> {
    match path {
        Some(p) => fs::write(p, data).map_err(|e| at(p, e)),
        None => Ok(io::stdout().write_all(data)?),
    }
}

/// Decode a hex string argument (empty -> empty slice).
pub fn decode_hex_arg(hex_str: Option<&str>) -> Result<Vec<u8>, CliError> {
    match hex_str {
        Some(s) if !s.is_empty() => Ok(hex::decode(s)?),
        _ => Ok(Vec::new()),
    }
}
