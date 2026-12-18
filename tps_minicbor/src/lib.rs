/***************************************************************************************************
 * Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries
 * SPDX-License-Identifier: MIT
 **************************************************************************************************/
#![no_std]
//! # tps_minicbor
//!
//! A CBOR encoder/decoder supporting deterministic encoding and optimized for
//! embedded and no_std targets. Compliance with RFC8949 has been a significant
//! focus in this implementation, with the intent that it can be used in most
//! applications of CBOR. The key exception to this rule is that indefinite
//! length encoding is not supported.
//!
//! # Features
//!
//! The default configuration of tps_minicbor does not require an allocator and is
//! largely intended to support `no_std` targets. It performs serialization to
//! and from provided byte buffers (which will usually be arrays on `no_std`
//! targets, but can be anything slice-like).
//!
//! The encoder performs preferred serialization as defined in RFC8949,
//! section 4.1.
//!
//! The following features from RFC8949 are supported on `no_std` targets:
//!
//! - Integer values are encoded in their smallest representation as major
//!   type 0 or 1. There are conversion functions to and from all Rust
//!   integer types for values that fit within the ranges defined for major
//!   types 0 and 1 (i.e. some u128 and i128 values cannot be serialized).
//!   - Negative integers are managed as a Rust `i64` types. This means that
//!     there are some infelicities with using the highest value negative
//!     CBOR values.
//! - Integer, `tstr`, and `bstr` values are all supported as map keys, encoded
//!   in the shortest form for integers.
//! - Simple values (range-checked at call-time).
//! - Support for CBOR tags. There is no special support for the IANA allocated
//!   _invalid tag_ numbers. Applications will need to manage these where
//!   relevant (if you do not know what this is, you probably don't care).
//! - Support for CBOR array and map types.
//!   - Arrays and maps are constructed using a builder pattern, with the
//!     length-related parameters being calculated and serialized automatically
//!     when `.end()` is called.
//!   - Arrays and maps can be nested to a user-controllable depth. There is
//!     a convenience typedef that allocates for support of a depth of four
//!     levels as a trade-off between convenience and memory size requirements.
//!
//! > Note: The way that automatic fix-up of array and map sizes is performed,
//! > in conjunction with support for nested structures, means that the encoding
//! > buffer provided needs to be slightly larger than the final encoded size of
//! > the CBOR structure.
//!
//! # Optional Features
//!
//! There is no `default` feature set: a plain dependency on this crate gets the `no_std` core and
//! nothing else. Everything below is opt-in.
//!
//! ## When `std` is enabled
//!
//! Under the _std_ feature:
//!
//! - The `std::io::Write` sinks for diagnostic output --- `write_diagnostic_io`,
//!   `write_diagnostic_all_io`, `write_diagnostic_pretty_io` and
//!   `write_diagnostic_pretty_all_io`. These need `diagnostic` as well; the `core::fmt::Write`
//!   forms of the same calls do not need `std` at all.
//! - It is implied by `diagnostic` and `edn`.
//!
//! **Correction.** This section used to say that the _std_ feature was what provided
//! `std::error::Error` for [`EncodeError`] and [`DecodeError`], and that
//! `deterministic_encoding` required it. Neither is so. Both error types derive
//! `thiserror::Error` unconditionally, and `thiserror` is depended on with
//! `default-features = false`, so the impl is `core::error::Error` --- present with no features
//! enabled, in a `#![no_std]` crate, and `std::error::Error` is the same trait re-exported.
//! `deterministic_encoding` is `[]` in `Cargo.toml` and builds under
//! `--no-default-features`; see its own section below for why it needs no allocation.
//!
//! ## Standard tag values
//!
//! Under the _standard_tags_ feature:
//!
//! - Support for encoding and decoding standard tagged types defined in
//!   RFC 8949. Values are **not** checked on encode or decode. Upper layers
//!   are expected to manage this.
//!
//! ## Deterministic encoding
//!
//! Under the _deterministic_encoding_ feature:
//!
//! - Support for _deterministic encoding_ as defined in RFC 8949 section 4.2:
//!   - Use of preferred serialization (always true in tps_minicbor)
//!   - No use of indefinite length values (not supported)
//!   - Map keys (of any type, including `bstr`) are sorted by pure bytewise
//!     lexicographic comparison of their encoded bytes, per the core
//!     deterministic encoding requirements of RFC 8949 section 4.2.1.
//!   - Duplicate map keys are detected when [`MapBuilder::end`] is called.
//!     Duplicate keys cause [`EncodeError::DuplicateKey`] to be returned.
//!   - NaN values are always canonicalized to the quiet NaN encoded in the
//!     shortest form (`f16::NAN`), regardless of the input payload or
//!     signaling bit, as a deliberate crate policy for deterministic output.
//!
//! This feature does **not** require `std` or an allocator. The buffer the sort works in is the
//! caller's: `encode_deterministic` takes it as its third argument, and
//! `EncoderStd::new_deterministic` as its second. A map whose keys are already in canonical order
//! needs no scratch buffer at all --- build it with `map_presorted` or `map_with_len_presorted`,
//! which verify the order rather than imposing it and report
//! [`EncodeError::KeysNotSorted`] or [`EncodeError::DuplicateKey`] from [`MapBuilder::end`].
//!
//! ## Floating point support
//!
//! The _float_ feature enables support for all CBOR floating point types. These
//! are encoded in their shortest form, as required for both preferred and
//! deterministic encoding
//!
//! With the `float` feature enabled, floating-point values are encoded using
//! the smallest CBOR float width that preserves the value, and NaNs are
//! canonicalized to the preferred half-precision NaN encoding.
//!
//! The _float_ feature uses the [_half_](https://crates.io/crates/half) crate, depended on with
//! `default-features = false`, to provide the CBOR `f16` type.
//!
//! ## Diagnostic output
//!
//! The _diagnostic_ feature enables support for decoding CBOR into the diagnostic
//! format described in RFC 8949, section 8. It implies `std`, and pulls in
//! [_ryu_](https://crates.io/crates/ryu) for float formatting.
//!
//! ## EDN input
//!
//! The _edn_ feature is the reverse direction: `parse_edn` reads CBOR extended diagnostic notation
//! and produces CBOR. It implies `std` and `float`.
//!
//! ## Byte spans
//!
//! The _spans_ feature gives every decoded item the byte range it occupies, through
//! `Decoder::decode_with_span` and `next_with_span`, `Array::iter_with_span` and
//! `Map::iter_with_span`, and `TaggedItem::item_with_span`. Each range is relative to the data the
//! thing yielding it owns rather than to the whole input --- a nested array's item spans start
//! from just after that array's own header --- so a caller descending a document adds the offsets
//! as it goes. With `diagnostic` also enabled it adds
//! `write_diagnostic_pretty_all_fmt_with_spans`, which returns the rendered text together with a
//! table relating CBOR ranges to text ranges.
//!
//! The `Encoder` type uses a const-generic nesting depth parameter. For a
//! convenient default (depth 4), use [`EncoderStd`].
//!
//! # Examples
//!
//! Simplest example: encode an integer value on a buffer. The [`encode`] function is
//! provided as a convenience to encode a single CBOR value. Mostly you will use the
//! [`Encoder`] trait which supports a builder-like pattern.
//!
//! ```rust
//! use tps_minicbor::{encode, Encoder};
//! # use tps_minicbor::EncodeError;
//! # fn main() -> Result<(), EncodeError> {
//! let mut buf = [0u8; 16];
//! let len = encode(&42u64, &mut buf)?;
//! assert_eq!(&buf[..len], &[0x18, 0x2a]);
//!
//! let mut encoder = Encoder::<1>::new(&mut buf);
//! encoder.insert(42u64)?;
//! assert_eq!(&buf[..len], &[0x18, 0x2a]);
//! # Ok(())
//! # }
//! ```
//!
//! Encode values into an array. The nesting of array inserts is for clarity - it is not
//! required from a functional perspective.
//!
//! ```rust
//! use tps_minicbor::Encoder;
//! # use tps_minicbor::EncodeError;
//! # fn main() -> Result<(), EncodeError> {
//! let mut buf = [0u8; 16];
//! let mut encoder = Encoder::<2>::new(&mut buf);
//! let mut array = encoder.array()?;
//! {
//!     array.insert(1u8)?;
//!     array.insert(2u8)?;
//!     array.insert(3u8)?;
//! }
//! array.end()?;
//! assert_eq!(encoder.encoded(), &[0x83, 0x01, 0x02, 0x03]);
//! # Ok(())
//! # }
//! ```
//!
//! Encode a floating point value, assuming that the "float" feature is defined.
//!
//! ```rust
//! # #[cfg(feature = "float")]
//! # {
//! use tps_minicbor::encode;
//! let mut buf = [0u8; 16];
//! let len = encode(&1.5f32, &mut buf).unwrap();
//! assert_eq!(&buf[..len], &[0xf9, 0x3e, 0x00]);
//! # }
//! ```
//!
//! Examples showing how to use nesting depth. [`EncoderStd`] is a typedef for a CBOR
//! encoder with a maximum nesting depth of 4. If you want a different depth, supply
//! the required depth as a constant when creating the [`Encoder`].
//!
//! ```rust
//! use tps_minicbor::{EncoderStd, Encoder};
//!
//! let mut buf = [0u8; 16];
//! let mut enc = EncoderStd::new(&mut buf);
//! enc.insert(1u8).unwrap();
//! assert_eq!(enc.encoded(), &[0x01]);
//!
//! let mut buf = [0u8; 16];
//! let mut enc = Encoder::<8>::new(&mut buf);
//! enc.insert(2u8).unwrap();
//! assert_eq!(enc.encoded(), &[0x02]);
//! ```
//!
//! A simple example of decoding data:
//!
//! ```rust
//! use tps_minicbor::{Decoder, Item};
//! # use tps_minicbor::DecodeError;
//! # fn main() -> Result<(), DecodeError> {
//! let data = [0x01];
//! let mut dec = Decoder::new(&data);
//! let item = dec.decode()?;
//! assert!(matches!(item, Item::Unsigned(1)));
//! # Ok(())
//! # }
//! ```

// Pull in std if we are testing or if it is defined as feature (because we run tests on a
// platform supporting I/O and full feature set).
#[cfg(any(feature = "std", test))]
extern crate std;

#[cfg(feature = "float")]
pub use decoder::Float;

#[cfg(feature = "standard_tags")]
pub use tags::standard_tags;

#[cfg(feature = "float")]
pub use encoder::FloatType;
#[cfg(feature = "deterministic_encoding")]
pub use encoder::encode_deterministic;
pub use encoder::{
    ArrayBuilder, EncodeItem, Encoder, MapBuilder, MapValueBuilder, Simple, Sizer, Tag, TagBuilder,
    Undefined, encode, encoded_len,
};

pub use decoder::{
    Array, ArrayDecodeIter, ArrayIter, Decode, Decoder, Item, Map, MapDecodeIter, MapIter,
    TaggedItem, decode,
};

use core::ops::{Deref, DerefMut};

// CBOR major types
pub(crate) const MAJOR_UNSIGNED: u8 = 0;
pub(crate) const MAJOR_NEGATIVE: u8 = 1;
pub(crate) const MAJOR_BYTES: u8 = 2;
pub(crate) const MAJOR_TEXT: u8 = 3;
pub(crate) const MAJOR_ARRAY: u8 = 4;
pub(crate) const MAJOR_MAP: u8 = 5;
pub(crate) const MAJOR_TAG: u8 = 6;
pub(crate) const MAJOR_SIMPLE: u8 = 7;

/// A CBOR major type, as carried in the top three bits of a data item's first
/// byte.
///
/// Returned by [`Decoder::peek_major`], which reports the major type of the next
/// item without consuming it. Generated decoders use it to dispatch between the
/// alternatives of a type choice: where the alternatives differ in major type the
/// choice is decidable with no lookahead and no rewind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Major {
    /// Major type 0: unsigned integer.
    Unsigned,
    /// Major type 1: negative integer.
    Negative,
    /// Major type 2: byte string.
    Bytes,
    /// Major type 3: text string.
    Text,
    /// Major type 4: array.
    Array,
    /// Major type 5: map.
    Map,
    /// Major type 6: tagged item.
    Tag,
    /// Major type 7: simple value, including the booleans, `null`, `undefined`
    /// and the floating point values.
    Simple,
}

impl Major {
    /// The three-bit major type number, as it appears in bits 5..=7 of a data
    /// item's first byte.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use tps_minicbor::Major;
    ///
    /// assert_eq!(Major::Map.as_bits(), 5);
    /// ```
    #[must_use]
    pub const fn as_bits(self) -> u8 {
        match self {
            Self::Unsigned => MAJOR_UNSIGNED,
            Self::Negative => MAJOR_NEGATIVE,
            Self::Bytes => MAJOR_BYTES,
            Self::Text => MAJOR_TEXT,
            Self::Array => MAJOR_ARRAY,
            Self::Map => MAJOR_MAP,
            Self::Tag => MAJOR_TAG,
            Self::Simple => MAJOR_SIMPLE,
        }
    }

    /// The major type named by the top three bits of `byte`.
    ///
    /// All eight possible values name a major type, so this is total: it cannot
    /// fail and cannot panic.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use tps_minicbor::Major;
    ///
    /// assert_eq!(Major::from_initial_byte(0xa1), Major::Map);
    /// ```
    #[must_use]
    pub const fn from_initial_byte(byte: u8) -> Self {
        Self::from_bits(byte >> 5)
    }

    /// The major type named by the low three bits of `bits`.
    ///
    /// Takes the major type number rather than a whole initial byte, for the
    /// decoder's internal paths that have already split the header.
    pub(crate) const fn from_bits(bits: u8) -> Self {
        match bits & 0x07 {
            MAJOR_UNSIGNED => Self::Unsigned,
            MAJOR_NEGATIVE => Self::Negative,
            MAJOR_BYTES => Self::Bytes,
            MAJOR_TEXT => Self::Text,
            MAJOR_ARRAY => Self::Array,
            MAJOR_MAP => Self::Map,
            MAJOR_TAG => Self::Tag,
            // Only MAJOR_SIMPLE remains; written as a wildcard so the match is
            // exhaustive without an unreachable arm, since panic aborts here.
            _ => Self::Simple,
        }
    }

    /// The RFC 8949 name of this major type, for diagnostics.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use tps_minicbor::Major;
    ///
    /// assert_eq!(Major::Text.name(), "text string");
    /// ```
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unsigned => "unsigned integer",
            Self::Negative => "negative integer",
            Self::Bytes => "byte string",
            Self::Text => "text string",
            Self::Array => "array",
            Self::Map => "map",
            Self::Tag => "tag",
            Self::Simple => "simple or float value",
        }
    }
}

impl core::fmt::Display for Major {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.name())
    }
}

// Largest possible length of a CBOR header (Major Type + Additional Information + Length)
pub(crate) const MAX_HEADER_LEN: usize = 9;

/// Default nesting depth used by [`EncoderStd`].
pub const DEFAULT_NESTING_DEPTH: usize = 4;

/// Maximum array/map/tag nesting depth [`Decoder`] will follow while
/// validating or traversing untrusted CBOR input, bounding stack usage
/// against maliciously deep input. Exceeding it returns
/// [`DecodeError::NestingTooDeep`].
pub(crate) const MAX_DECODE_DEPTH: usize = 64;
mod decoder;
#[cfg(feature = "edn")]
mod edn;
mod encoder;
#[cfg(feature = "standard_tags")]
mod tags;
#[cfg(feature = "edn")]
pub use edn::{EdnError, parse_edn};

/******************************************************************************
 * Error Types
 ******************************************************************************/

/// Errors that can occur during CBOR encoding.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum EncodeError {
    /// The provided buffer is not large enough to hold the encoded CBOR structure. The value is
    /// the exact number of bytes the complete output would have required.
    #[error("encode buffer too small: needed {0} bytes")]
    OutOfSpace(usize),
    /// The value you are trying to encode is invalid or not supported.
    #[error("invalid or unsupported value")]
    InvalidValue,
    /// You have attempted to nest arrays and/or maps too deeply. Increase the nesting depth.
    #[error("array/map nesting depth exceeded")]
    NestingTooDeep,
    /// You have attempted to put more than one CBOR item into a tag. CBOR doesn't allow this.
    #[error("CBOR tag must wrap exactly one item")]
    TagRequiresSingleItem,
    /// A duplicate map key was detected during deterministic encoding.
    #[error("duplicate map key")]
    DuplicateKey,
    /// A map opened with [`Encoder::map_presorted`] or
    /// [`Encoder::map_with_len_presorted`] was given keys that are not in RFC
    /// 8949 section 4.2.1 bytewise order.
    ///
    /// Those entry points ask the caller to supply keys already in canonical
    /// order so that the encoder can verify rather than sort, which needs no
    /// scratch buffer. This is what the encoder reports when the promise is not
    /// kept. Use [`Encoder::map`] or [`Encoder::map_with_len`] on a deterministic
    /// encoder to have the keys sorted instead.
    #[error("map keys supplied out of canonical order")]
    KeysNotSorted,
    /// An item borrowed from a decoder and passed back for re-encoding could not
    /// be re-read.
    ///
    /// The decoder's view types - [`Item`], [`Array`], [`Map`] and
    /// [`TaggedItem`] - borrow their content as encoded bytes and only decode it
    /// on demand, so a defect that the original decode walked past can surface
    /// here instead: invalid UTF-8 inside a text string, for instance, which is
    /// not checked when a subtree is skipped. The wrapped [`DecodeError`] says
    /// what was wrong with the borrowed bytes.
    #[error("malformed CBOR item passed through for re-encoding: {0}")]
    MalformedItem(DecodeError),
}

#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
/// Errors returned while decoding CBOR data.
///
/// The variants fall on two axes, and the distinction matters to anything that
/// has to explain a failure to a human:
///
/// - *the input is not CBOR* --- [`UnexpectedEof`](DecodeError::UnexpectedEof),
///   [`InvalidAdditionalInfo`](DecodeError::InvalidAdditionalInfo),
///   [`IndefiniteLength`](DecodeError::IndefiniteLength),
///   [`InvalidUtf8`](DecodeError::InvalidUtf8),
///   [`TrailingBytes`](DecodeError::TrailingBytes),
///   [`NestingTooDeep`](DecodeError::NestingTooDeep);
/// - *the input is valid CBOR but not what was asked for* ---
///   [`TypeMismatch`](DecodeError::TypeMismatch),
///   [`UnexpectedItem`](DecodeError::UnexpectedItem),
///   [`OutOfRange`](DecodeError::OutOfRange).
///
/// [`FloatDisabled`](DecodeError::FloatDisabled) is on neither axis: the input
/// is CBOR and matches, but this build cannot represent it.
///
/// The enum is `#[non_exhaustive]`, so later releases can add variants --- a
/// byte offset carried alongside the cause is the expected next addition ---
/// without that being a breaking change.
#[non_exhaustive]
pub enum DecodeError {
    /// End of buffer reached before fully decoding CBOR item.
    #[error("unexpected end of CBOR input")]
    UnexpectedEof,
    /// The Additional Info field contains an invalid or unexpected value.
    #[error("invalid additional info field")]
    InvalidAdditionalInfo,
    /// CBOR contains indefinite length constructions, which are not supported.
    #[error("indefinite-length encoding not supported")]
    IndefiniteLength,
    /// A CBOR tstr contains an invalid UTF8 encoding.
    #[error("text string contains invalid UTF-8")]
    InvalidUtf8,
    /// Unexpected trailing bytes in the decode buffer.
    #[error("unexpected trailing bytes")]
    TrailingBytes,
    /// Floating point values found and feature "float" is not enabled.
    #[error("float values require the 'float' feature")]
    FloatDisabled,
    /// The input is well-formed CBOR, but its major type is not the one that
    /// was asked for.
    ///
    /// This is a schema violation, not a malformed document, and it is the
    /// error a generated decoder reports when a document does not match the
    /// CDDL it was generated from.
    ///
    /// Where more than one major type would have been accepted --- a CDDL `int`
    /// admits both unsigned and negative integers, for instance --- `expected`
    /// names the first of them. `found` is always exact.
    #[error("expected {expected}, found {found}")]
    TypeMismatch {
        /// The major type that was asked for.
        expected: Major,
        /// The major type actually present in the input.
        found: Major,
    },
    /// The input is well-formed CBOR of the major type that was asked for, but
    /// is still not the expected item.
    ///
    /// Also a schema violation. It is reported where the major type is too
    /// coarse to carry the distinction: CBOR `false`, `null`, `undefined`, the
    /// simple values and the floats all share major type 7, so asking for
    /// `null` and finding `undefined` is this error rather than a
    /// [`TypeMismatch`](DecodeError::TypeMismatch). Array and map arity
    /// mismatches are reported the same way.
    #[error("unexpected CBOR item type")]
    UnexpectedItem,
    /// Out of range for conversion
    #[error("value out of range for target type")]
    OutOfRange,
    /// Array/map/tag nesting exceeded the maximum depth the decoder will follow.
    #[error("array/map/tag nesting depth exceeded")]
    NestingTooDeep,
}

#[cfg(feature = "diagnostic")]
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
/// Errors returned while formatting CBOR diagnostic notation.
pub enum DiagnosticError {
    /// An error was found in the CBOR ([`DecodeError`] gives more info.
    #[error("CBOR decode error: {0}")]
    Decode(#[from] DecodeError),
    /// The output buffer provided is too small to hold the diagnostic output.
    #[error("output buffer too small for diagnostic notation")]
    OutOfSpace,
    /// Error in text formatting function, generally result of a core::fmt::FmtError.
    #[error("formatting error")]
    FmtError,
}

#[cfg(feature = "diagnostic")]
impl From<core::fmt::Error> for DiagnosticError {
    fn from(_: core::fmt::Error) -> Self {
        Self::FmtError
    }
}

/******************************************************************************
 * Exported CBOR Encoder API
 ******************************************************************************/

/// Convenience encoder with the default nesting depth.
///
/// # Examples
///
/// ```rust
/// use tps_minicbor::{EncoderStd, Encoder};
///
/// let mut buf = [0u8; 16];
/// let mut enc = EncoderStd::new(&mut buf);
/// enc.insert(1u8).unwrap();
/// assert_eq!(enc.encoded(), &[0x01]);
/// ```
pub struct EncoderStd<'a>(Encoder<'a, DEFAULT_NESTING_DEPTH>);

impl<'a> EncoderStd<'a> {
    /// Create an [`EncoderStd`] wrapping the provided buffer.
    #[must_use]
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self(Encoder::<DEFAULT_NESTING_DEPTH>::new(buf))
    }

    /// Create an [`EncoderStd`] that reports the exact number of bytes an overflowing encode
    /// would have required. See [`Encoder::new_with_overflow`] for details.
    #[must_use]
    pub fn new_with_overflow(buf: &'a mut [u8], overflow_scratch: &'a mut [u8]) -> Self {
        Self(Encoder::<DEFAULT_NESTING_DEPTH>::new_with_overflow(
            buf,
            overflow_scratch,
        ))
    }

    /// Create an [`EncoderStd`] with deterministic map key ordering.
    ///
    /// The scratch buffer must not alias the output buffer and must be at least as
    /// large as the output buffer to handle worst-case maps. Returns
    /// [`EncodeError::OutOfSpace`] if the scratch buffer is smaller.
    #[cfg(feature = "deterministic_encoding")]
    #[must_use = "returns an error if the scratch buffer is too small"]
    pub fn new_deterministic(
        buf: &'a mut [u8],
        scratch: &'a mut [u8],
    ) -> Result<Self, EncodeError> {
        Ok(Self(Encoder::<DEFAULT_NESTING_DEPTH>::new_deterministic(
            buf, scratch,
        )?))
    }

    /// Unwrap to the underlying [`Encoder`].
    #[must_use]
    pub fn into_inner(self) -> Encoder<'a, DEFAULT_NESTING_DEPTH> {
        self.0
    }
}

impl<'a> Deref for EncoderStd<'a> {
    type Target = Encoder<'a, DEFAULT_NESTING_DEPTH>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> DerefMut for EncoderStd<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
