//! Immutable declaration indexing and source-independent semantic preparation.

use std::sync::Mutex;

use folio_format_declarations::DeclarationBundle;

use super::{
    AnalysisCancelled, Arc, BTreeMap, Diagnostic, ExternalScript, OwnerId, ScriptInfo, World,
    cancellation::Cancellation, key, script_from_external, validate_external_defaults,
    validate_external_initializers, validate_external_world,
};

#[derive(Default)]
pub(crate) struct ExternalDeclarations {
    pub(crate) bundles: Vec<Arc<DeclarationBundle>>,
    index: BTreeMap<String, (usize, usize)>,
    pub(super) entries: Vec<ExternalEntry>,
    pub(super) diagnostics: Vec<Diagnostic>,
    validation: Mutex<Option<ExternalValidation>>,
}

#[cfg(test)]
mod tests;

/// Only roots inherited by selected dependencies can change their state contracts.
struct ExternalValidation {
    source_headers: Vec<(String, Option<String>)>,
    ancestors: BTreeMap<String, Arc<ScriptInfo>>,
    diagnostics: Arc<Vec<Diagnostic>>,
}

pub(super) struct ExternalEntry {
    pub(super) info: Arc<ScriptInfo>,
    pub(super) diagnostics: Vec<Diagnostic>,
}

impl ExternalDeclarations {
    /// Prepare signatures and literal checks once for all views of these API inputs.
    pub(crate) fn new(bundles: Vec<Arc<DeclarationBundle>>) -> Self {
        let mut index = BTreeMap::new();
        let mut entries = Vec::new();
        let mut issues = Vec::new();
        for (bundle_index, bundle) in bundles.iter().enumerate() {
            let Some(dialect) =
                folio_papyrus::PapyrusDialect::from_declaration_profile(&bundle.profile)
            else {
                issues.push(Diagnostic::new(
                    "semantic.declaration-profile",
                    super::Severity::Error,
                    format!("unsupported declaration profile {}", bundle.profile),
                ));
                continue;
            };
            for (script_index, script) in bundle.scripts.iter().enumerate() {
                index
                    .entry(key(&script.name))
                    .or_insert((bundle_index, script_index));
                let info = Arc::new(script_from_external(script, dialect));
                let mut diagnostics = Vec::new();
                validate_external_initializers(script, dialect, &mut diagnostics);
                validate_external_defaults(&info, &mut diagnostics);
                entries.push(ExternalEntry { info, diagnostics });
            }
        }
        tracing::debug!(
            scripts = entries.len(),
            selected = index.len(),
            "prepared external analysis inputs"
        );
        Self {
            bundles,
            index,
            entries,
            diagnostics: issues,
            validation: Mutex::default(),
        }
    }

    pub(crate) fn script(&self, name: &str) -> Option<&ExternalScript> {
        let &(bundle, script) = self.index.get(&key(name))?;
        Some(&self.bundles[bundle].scripts[script])
    }

    /// Keep a bounded cache while allowing older views to retain their own diagnostics.
    pub(super) fn validate_world(
        &self,
        world: &World,
        roots: &BTreeMap<OwnerId, String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Arc<Vec<Diagnostic>>, AnalysisCancelled> {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        let mut checks = Cancellation::new(cancelled);
        let mut source_headers = Vec::with_capacity(roots.len());
        for name in roots.values() {
            checks.check()?;
            let script = &world.scripts[name];
            source_headers.push((name.clone(), script.parent.as_deref().map(key)));
        }
        {
            let validation = self
                .validation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = validation.as_ref()
                && cached.source_headers == source_headers
                && cached.ancestors.iter().all(|(name, old)| {
                    world
                        .scripts
                        .get(name)
                        .is_some_and(|current| Arc::ptr_eq(current, old) || current == old)
                })
            {
                tracing::trace!("reused external world validation");
                return Ok(Arc::clone(&cached.diagnostics));
            }
        }
        // No mutex spans semantic work: independent generations may be cancelled separately.
        let mut ancestors = BTreeMap::new();
        let diagnostics = Arc::new(validate_external_world(world, &mut ancestors, cancelled)?);
        *self
            .validation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ExternalValidation {
            source_headers,
            ancestors,
            diagnostics: Arc::clone(&diagnostics),
        });
        tracing::debug!(diagnostics = diagnostics.len(), "validated external world");
        Ok(diagnostics)
    }
}
