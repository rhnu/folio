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
    let mut normalized = DeclarationBundle {
        format: bundle.format.clone(),
        schema: bundle.schema,
        profile: bundle.profile.clone(),
        origin: Origin {
            source: String::new(),
            input_digest: None,
        },
        scripts: bundle
            .scripts
            .iter()
            .filter(|script| selected(script))
            .cloned()
            .collect(),
    };
    for script in &mut normalized.scripts {
        script.source = None;
        script.documentation = None;
        script.flags.sort();
        script
            .imports
            .sort_by_key(|name| (name.to_ascii_lowercase(), name.clone()));
        normalize_members(&mut script.members);
        for state in &mut script.states {
            state.documentation = None;
            normalize_members(&mut state.members);
        }
        script
            .states
            .sort_by_key(|state| state.name.to_ascii_lowercase());
    }
    normalized
        .scripts
        .sort_by_key(|script| script.name.to_ascii_lowercase());
    let bytes = serde_json::to_vec(&normalized).expect("declaration facts are serializable");
    blake3::hash(&bytes).to_hex().to_string()
}

fn normalize_members(members: &mut [Member]) {
    for member in members.iter_mut() {
        member.documentation = None;
        member.flags.sort();
    }
    members.sort_by_key(|member| (member.name.to_ascii_lowercase(), member.kind()));
}

#[cfg(test)]
mod tests;
