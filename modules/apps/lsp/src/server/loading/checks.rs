//! Optional checks may report project errors after readiness, but cannot revoke
//! a published semantic view. Cancellation still discards the entire result.
use folio_build::{ProjectSnapshot, check::TargetCheckCache, execute::BuildError};
use folio_diagnostics::{Diagnostic, Severity};
use folio_lint::{ConfigError, LintConfig, lint_script};

use super::{Arc, BTreeMap, ManifestIssue, PositionEncoding, Report};

#[derive(Default)]
pub(super) struct ProjectChecks {
    target: TargetCheckCache,
    lint: BoundLint,
}

struct BoundLint {
    rules: BTreeMap<String, String>,
    config: Result<LintConfig, ConfigError>,
    files: BTreeMap<folio_source::FileId, (Arc<folio_hir::Script>, Vec<Diagnostic>)>,
}

impl Default for BoundLint {
    fn default() -> Self {
        Self {
            rules: BTreeMap::new(),
            config: Ok(LintConfig::default()),
            files: BTreeMap::new(),
        }
    }
}

impl ProjectChecks {
    pub(super) fn bind(&mut self, rules: &BTreeMap<String, String>) {
        if &self.lint.rules != rules {
            self.lint = BoundLint {
                rules: rules.clone(),
                config: LintConfig::from_rules(rules),
                files: BTreeMap::new(),
            };
        }
    }

    pub(super) fn collect(
        &mut self,
        snapshot: &ProjectSnapshot,
        manifest: Option<&std::path::Path>,
        encoding: PositionEncoding,
        obsolete: &dyn Fn() -> bool,
    ) -> Option<Report> {
        let mut diagnostics = target_diagnostics(self.target.check(snapshot, obsolete), || {
            snapshot.view().diagnostics()
        })?;
        let lint = &mut self.lint;
        let config = match &lint.config {
            Ok(config) => config.clone(),
            Err(error) => {
                let (ConfigError::UnknownRule(rule) | ConfigError::InvalidLevel { rule, .. }) =
                    error;
                let span = snapshot
                    .project()
                    .loaded()
                    .root
                    .manifest
                    .fields
                    .get(&format!("lint.rules.{rule}"))
                    .map(|field| field.start..field.end);
                return Some(Report {
                    diagnostics,
                    configuration: Some(ManifestIssue::new(
                        error.to_string(),
                        manifest,
                        span,
                        encoding,
                    )),
                });
            },
        };
        let view = snapshot.view();
        lint.files.retain(|file, _| view.sources.contains_key(file));
        for &file in view.sources.keys() {
            if obsolete() {
                return None;
            }
            // These rules and fixes expect Papyrus declarations. Reed diagnostics
            // are already included by the shared source and target checks.
            if matches!(
                view.analysis.language(file),
                Some(folio_hir::SourceLanguage::Papyrus(_))
            ) && let Some(script) = view.analysis.hir(file)
            {
                diagnostics.extend(lint.issues(file, script, &config).iter().cloned());
            }
        }
        Some(Report {
            diagnostics,
            configuration: None,
        })
    }
}

/// Planning can fail before the target checker looks at a single source.
fn target_diagnostics(
    result: Result<Vec<Diagnostic>, BuildError>,
    source: impl FnOnce() -> Vec<Diagnostic>,
) -> Option<Vec<Diagnostic>> {
    match result {
        Ok(diagnostics) => Some(diagnostics),
        Err(BuildError::Cancelled) => None,
        Err(error) => {
            let mut diagnostics = source();
            let code = if matches!(error, BuildError::Plan(_)) {
                "target.plan"
            } else {
                "target.check"
            };
            diagnostics.push(Diagnostic::new(code, Severity::Error, error.to_string()));
            Some(diagnostics)
        },
    }
}

impl BoundLint {
    fn issues(
        &mut self,
        file: folio_source::FileId,
        script: Arc<folio_hir::Script>,
        config: &LintConfig,
    ) -> &[Diagnostic] {
        if self
            .files
            .get(&file)
            .is_none_or(|(prior, _)| !Arc::ptr_eq(prior, &script))
        {
            let issues = lint_script(&script, config);
            self.files.insert(file, (script, issues));
        }
        &self.files[&file].1
    }
}

#[cfg(test)]
mod tests;
