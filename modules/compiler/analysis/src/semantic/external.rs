//! Immutable declaration indexing and source-independent semantic preparation.

use std::sync::Mutex;

use folio_format_declarations::DeclarationBundle;

use super::{
    AnalysisCancelled, Arc, BTreeMap, Diagnostic, ExternalScript, ScriptInfo, ScriptTable, World,
    cancellation::{Cancellation, checkpoint},
    key, script_from_external, validate_external_defaults, validate_external_initializers,
    validate_external_script,
};

#[derive(Default)]
pub(crate) struct ExternalDeclarations {
    pub(crate) bundles: Vec<Arc<DeclarationBundle>>,
    index: BTreeMap<String, ExternalEntry>,
    diagnostics: Vec<Diagnostic>,
    validation: Mutex<Option<Arc<ExternalValidation>>>,
}

#[cfg(test)]
mod tests;

/// Type existence and shadowing depend on the set of source names. Only
/// source ancestors contribute full signatures to external contracts.
struct ExternalValidation {
    source_names: Vec<String>,
    ancestors: BTreeMap<String, Arc<ScriptInfo>>,
    diagnostics: Arc<Vec<Diagnostic>>,
}

struct ExternalEntry {
    location: (usize, usize),
    info: Arc<ScriptInfo>,
    diagnostics: Vec<Diagnostic>,
}

impl ScriptTable {
    pub(super) fn get(&self, name: &str) -> Option<&Arc<ScriptInfo>> {
        self.sources
            .get(name)
            .or_else(|| self.external.index.get(name).map(|entry| &entry.info))
    }

    pub(super) fn contains_key(&self, name: &str) -> bool { self.get(name).is_some() }

    /// Both frontends collect candidates in their own sorted maps.
    pub(super) fn matching<'a>(
        &'a self,
        prefix: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a ScriptInfo)> {
        super::editor::prefix_entries(&self.sources, prefix)
            .map(|(name, script)| (name, script.as_ref()))
            .chain(
                super::editor::prefix_entries(&self.external.index, prefix)
                    .filter(|(name, _)| !self.sources.contains_key(*name))
                    .map(|(name, entry)| (name, entry.info.as_ref())),
            )
    }
}

fn conflict(name: &str) -> Diagnostic {
    Diagnostic::new(
        "semantic.duplicate-script",
        super::Severity::Error,
        format!("external script {name} conflicts with selected source"),
    )
}

impl ExternalDeclarations {
    /// Prepare signatures and literal checks once for all views of these API inputs.
    pub(crate) fn updated(&self, bundles: Vec<Arc<DeclarationBundle>>) -> Self {
        let mut index = BTreeMap::new();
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
                let std::collections::btree_map::Entry::Vacant(entry) =
                    index.entry(key(&script.name))
                else {
                    issues.push(conflict(&script.name));
                    continue;
                };
                let location = (bundle_index, script_index);
                // A new overlay can replace one declaration or change bundle order.
                // Reuse only facts independent of the rest of the selected world.
                if let Some(old) = self.index.get(entry.key()) {
                    let (prior_bundle, prior_script) = old.location;
                    let prior = &self.bundles[prior_bundle];
                    if Arc::ptr_eq(prior, bundle) && prior_script == script_index
                        || prior.profile == bundle.profile && &prior.scripts[prior_script] == script
                    {
                        entry.insert(ExternalEntry {
                            location,
                            info: Arc::clone(&old.info),
                            diagnostics: old.diagnostics.clone(),
                        });
                        continue;
                    }
                }
                let info = Arc::new(script_from_external(script, dialect));
                let mut diagnostics = Vec::new();
                validate_external_initializers(script, dialect, &mut diagnostics);
                validate_external_defaults(&info, &mut diagnostics);
                entry.insert(ExternalEntry {
                    location,
                    info,
                    diagnostics,
                });
            }
        }
        tracing::debug!(
            bundles = bundles.len(),
            selected = index.len(),
            "prepared external analysis inputs"
        );
        Self {
            bundles,
            index,
            diagnostics: issues,
            validation: Mutex::default(),
        }
    }

    pub(crate) fn script(&self, name: &str) -> Option<&ExternalScript> {
        let (bundle, script) = self.index.get(&key(name))?.location;
        Some(&self.bundles[bundle].scripts[script])
    }

    pub(super) fn len(&self) -> usize { self.index.len() }
}

impl ExternalValidation {
    fn matches(
        &self,
        world: &World,
        checks: &mut Cancellation<'_>,
    ) -> Result<bool, AnalysisCancelled> {
        let sources = &world.scripts.sources;
        if self.source_names.len() != sources.len() {
            return Ok(false);
        }
        for (name, current) in self.source_names.iter().zip(sources.keys()) {
            checks.check()?;
            if name != current {
                return Ok(false);
            }
        }
        for (name, prior) in &self.ancestors {
            checks.check()?;
            if sources.get(name) != Some(prior) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl World {
    /// Keep a bounded cache while allowing older views to retain their own diagnostics.
    pub(super) fn validate_external(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Arc<Vec<Diagnostic>>, AnalysisCancelled> {
        checkpoint(cancelled)?;
        let external = &self.scripts.external;
        let mut checks = Cancellation::new(cancelled);
        let cached = external
            .validation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cached) = cached
            && cached.matches(self, &mut checks)?
        {
            tracing::trace!("reused external world validation");
            return Ok(Arc::clone(&cached.diagnostics));
        }
        // No mutex spans semantic work: independent generations may be cancelled separately.
        let mut ancestors = BTreeMap::new();
        let mut diagnostics = external.diagnostics.clone();
        for (name, entry) in &external.index {
            checks.check()?;
            if self.scripts.sources.contains_key(name) {
                diagnostics.push(conflict(&entry.info.name));
                continue;
            }
            diagnostics.extend_from_slice(&entry.diagnostics);
            validate_external_script(
                self,
                &entry.info,
                &mut ancestors,
                &mut diagnostics,
                &mut checks,
            )?;
        }
        let source_names = self.scripts.sources.keys().cloned().collect();
        checkpoint(cancelled)?;
        let diagnostics = Arc::new(diagnostics);
        *external
            .validation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Arc::new(ExternalValidation {
                source_names,
                ancestors,
                diagnostics: Arc::clone(&diagnostics),
            }));
        tracing::debug!(diagnostics = diagnostics.len(), "validated external world");
        Ok(diagnostics)
    }
}
