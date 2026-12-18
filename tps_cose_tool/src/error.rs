/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CliError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("COSE error: {0}")]
    Cose(#[from] tps_cose::CoseError),

    #[error("hex decode error: {0}")]
    Hex(#[from] hex::FromHexError),

    /// The inputs are valid but the operation they ask for is not available.
    ///
    /// An unsupported curve, a key with no private component, a detached payload where an
    /// attached one is required: nothing is wrong with the file, it just cannot be used this way.
    #[error("{0}")]
    Unsupported(String),

    /// A failure in the host environment rather than in the input.
    ///
    /// Only the random number generator, which has no recovery and nothing a caller could do
    /// differently. Separated out so that [`CliError::kind`] does not have to describe a failed
    /// `SystemRandom` as something the caller asked for.
    #[error("{0}")]
    Internal(String),
}

impl CliError {
    pub fn msg(s: impl Into<String>) -> Self {
        Self::Unsupported(s.into())
    }

    pub fn internal(s: impl Into<String>) -> Self {
        Self::Internal(s.into())
    }

    /// Split a COSE result into a verdict and a failure, returning `None` for "not authentic".
    ///
    /// [`tps_cose::CoseError::InvalidSignature`] is the one variant that is not a failure of the
    /// operation: it *is* the operation's answer. `tps_cose` raises it both for a signature that
    /// does not verify and for an AEAD tag that does not check (`encrypt0.rs:524`, `:598`), which
    /// are the same statement -- this artifact was not produced by the holder of this key.
    ///
    /// Reporting it as an error would conflate "the answer is no" with "there is no answer", and a
    /// caller that cannot tell those apart will eventually retry a forgery as though it were a
    /// transient fault.
    pub fn verdict<T>(result: Result<T, tps_cose::CoseError>) -> Result<Option<T>, Self> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(tps_cose::CoseError::InvalidSignature) => Ok(None),
            Err(e) => Err(Self::Cose(e)),
        }
    }

    /// A stable identifier for this failure, for a caller that branches on it.
    ///
    /// Five kinds, which is the split that changes what a caller would do next: `io` means the
    /// file, `hex` means the argument it passed, `cose` means the artifact or key was rejected,
    /// `unsupported` means the operation is not available for these inputs, and `internal` means
    /// nothing it could have done differently. The `message` carries the detail and is written
    /// for a human; this is not, which is why the two are separate fields.
    pub fn kind(&self) -> &'static str {
        match self {
            CliError::Io(_) => "io",
            CliError::Cose(_) => "cose",
            CliError::Hex(_) => "hex",
            CliError::Unsupported(_) => "unsupported",
            CliError::Internal(_) => "internal",
        }
    }
}
