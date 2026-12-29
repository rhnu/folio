use folio_build::plan::PlanError;
use folio_source::{FileId, SourceSpan, TextRange};

use super::*;

#[test]
fn unsafe_artifact_names_preserve_located_source_errors() {
    let at = SourceSpan {
        file: FileId(0),
        range: TextRange { start: 11, end: 14 },
    };
    let result = target_diagnostics(
        Err(BuildError::Plan(PlanError::InvalidArtifact(
            "Foo - Copy.pex".into(),
        ))),
        || vec![Diagnostic::new("SCRIPT003", Severity::Error, "wrong script name").at(at)],
    )
    .unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].primary, Some(at));
    assert_eq!(result[1].code, "target.plan");
    assert!(result[1].message.contains("Foo - Copy.pex"));
    assert!(target_diagnostics(Err(BuildError::Cancelled), || panic!("cancelled")).is_none());
}

#[test]
fn invalid_lint_configuration_is_replaced_when_the_manifest_changes() {
    let mut checks = ProjectChecks::default();
    checks.bind(&BTreeMap::from([("papyrus.typo".into(), "warning".into())]));
    assert!(
        matches!(&checks.lint.config, Err(ConfigError::UnknownRule(name)) if name == "papyrus.typo")
    );
    checks.bind(&BTreeMap::new());
    assert!(checks.lint.config.is_ok());
}
