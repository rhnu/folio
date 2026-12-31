//! Portable declaration facts with parallel JSON and compressed binary carriers.

use std::sync::Arc;

mod codec;
mod model;
mod validation;
mod wire;

pub use codec::{DeclarationFormat, DecodeError, decode, encode};
pub use model::*;
pub use validation::validate;

pub const FORMAT: &str = "folio-declarations";
pub const SCHEMA_VERSION: u32 = 2;

/// A complete declaration model checked once and shared without mutable access.
/// Only this type can skip semantic validation when writing a carrier or cache record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedBundle(Arc<DeclarationBundle>);

impl TryFrom<DeclarationBundle> for ValidatedBundle {
    type Error = DecodeError;

    fn try_from(bundle: DeclarationBundle) -> Result<Self, Self::Error> {
        validate(&bundle)?;
        Ok(Self(Arc::new(bundle)))
    }
}

impl std::ops::Deref for ValidatedBundle {
    type Target = DeclarationBundle;

    fn deref(&self) -> &Self::Target { &self.0 }
}

impl ValidatedBundle {
    /// Share the model with project readers. Any edits through the returned handle
    /// require a separate copy while this validated snapshot is alive.
    #[must_use]
    pub fn shared(&self) -> Arc<DeclarationBundle> { Arc::clone(&self.0) }

    /// Return an editable model without carrying its validation status.
    #[must_use]
    pub fn into_inner(self) -> DeclarationBundle { Arc::unwrap_or_clone(self.0) }

    /// Mixed disk and editor inputs have no single on-disk digest. Omitting this
    /// optional provenance field preserves every declaration invariant.
    #[must_use]
    pub fn without_input_digest(mut self) -> Self {
        Arc::make_mut(&mut self.0).origin.input_digest = None;
        self
    }

    /// Encode the checked declarations as an uncompressed local cache payload.
    ///
    /// # Errors
    /// Rejects unrepresentable payloads and tuple capacity violations.
    pub fn encode_cache_payload(&self) -> Result<Vec<u8>, DecodeError> { wire::encode(self) }

    /// Read and validate an untrusted tuple stream from the local cache.
    ///
    /// # Errors
    /// Rejects oversized, malformed, or unsupported declaration tuples.
    pub fn decode_cache_payload(bytes: &[u8]) -> Result<Self, DecodeError> {
        if bytes.len() > validation::MAX_BYTES {
            return Err(validation::invalid(
                "payload",
                "cached declarations exceed capacity limit",
            ));
        }
        Self::try_from(wire::decode(bytes)?)
    }
}

/// Encode the declaration tuples without DEFLATE for a local, integrity-checked cache.
/// This internal payload is not a portable declaration carrier.
///
/// # Errors
/// Rejects invalid declarations and unrepresentable payloads.
pub fn encode_cache_payload(bundle: &DeclarationBundle) -> Result<Vec<u8>, DecodeError> {
    validate(bundle)?;
    wire::encode(bundle)
}

/// Decode a cached tuple stream using the same size, shape and semantic limits as carriers.
///
/// # Errors
/// Rejects oversized, malformed, or unsupported declaration tuples.
pub fn decode_cache_payload(bytes: &[u8]) -> Result<DeclarationBundle, DecodeError> {
    ValidatedBundle::decode_cache_payload(bytes).map(ValidatedBundle::into_inner)
}

/// API identity excludes provenance and ordering of unordered declarations.
/// Callers validate inputs before using this identity; parameter order is retained.
///
/// # Panics
/// Panics if declaration facts cannot be serialized as JSON.
pub fn semantic_digest(bundle: &DeclarationBundle) -> String {
    selected_semantic_digest(bundle, |_| true)
}

/// Hash only the scripts that actually supply APIs to a project.
/// Selection uses the caller's provider decisions before copying declaration data.
///
/// # Panics
/// Panics if declaration facts cannot be serialized as JSON.
pub fn selected_semantic_digest(
    bundle: &DeclarationBundle,
    selected: impl Fn(&Script) -> bool,
) -> String {
    use std::io::{BufWriter, Write};

    // Preserve the canonical carrier field order. Only the sorted script
    // references and one normalized script need to coexist while hashing.
    #[derive(serde::Serialize)]
    struct Api<'a> {
        format: &'a str,
        schema: u32,
        profile: &'a str,
        origin: Origin,
        scripts: Vec<ApiScript<'a>>,
    }
    let DeclarationBundle {
        format,
        schema,
        profile,
        origin: _,
        scripts,
    } = bundle;
    let mut scripts = scripts
        .iter()
        .filter(|script| selected(script))
        .map(ApiScript)
        .collect::<Vec<_>>();
    scripts.sort_by(|a, b| compare_names(&a.0.name, &b.0.name));
    let normalized = Api {
        format,
        schema: *schema,
        profile,
        origin: Origin {
            source: String::new(),
            input_digest: None,
        },
        scripts,
    };
    let mut digest = blake3::Hasher::new();
    {
        // Buffer the serializer's small writes before feeding the hasher.
        let mut writer = BufWriter::new(&mut digest);
        serde_json::to_writer(&mut writer, &normalized)
            .expect("declaration facts are serializable");
        writer.flush().expect("in-memory hashing is infallible");
    }
    digest.finalize().to_hex().to_string()
}

/// Normalize an individual script using the carrier's own serialization,
/// including parameter order and all signature facts specific to a member kind.
struct ApiScript<'a>(&'a Script);

impl serde::Serialize for ApiScript<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut script = self.0.clone();
        script.source = None;
        script.documentation = None;
        script.flags.sort();
        script
            .imports
            .sort_by(|a, b| compare_names(a, b).then_with(|| a.cmp(b)));
        normalize_members(&mut script.members);
        for state in &mut script.states {
            state.documentation = None;
            normalize_members(&mut state.members);
        }
        script
            .states
            .sort_by(|a, b| compare_names(&a.name, &b.name));
        script.serialize(serializer)
    }
}

/// Compare folded UTF-8 bytes without allocating a string for each comparison.
fn compare_names(left: &str, right: &str) -> std::cmp::Ordering {
    left.bytes()
        .map(|b| b.to_ascii_lowercase())
        .cmp(right.bytes().map(|b| b.to_ascii_lowercase()))
}

fn normalize_members(members: &mut [Member]) {
    for member in members.iter_mut() {
        member.documentation = None;
        member.flags.sort();
    }
    members.sort_by(|a, b| compare_names(&a.name, &b.name).then_with(|| a.kind().cmp(&b.kind())));
}

#[cfg(test)]
mod tests;
