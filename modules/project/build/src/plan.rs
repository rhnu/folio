//! Deterministic project planning before semantic and target-specific work.

use folio_project_model::PackageId;
use folio_project_resolve::ResolvedProject;
use serde::Serialize;

/// A versioned root package and its target identify one build unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BuildUnit {
    pub id: String,
    pub package: PackageId,
    pub target: String,
    pub format: String,
    pub scripts: Vec<PlannedScript>,
}

/// A selected source provider, with its portable package-relative provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlannedScript {
    pub script: String,
    pub source_path: String,
    pub package: PackageId,
    pub artifact_path: String,
}

/// The resolved package graph projected into serial build tasks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProjectPlan {
    pub schema: u32,
    pub root: PackageId,
    pub output: String,
    pub units: Vec<BuildUnit>,
    pub external_requirements: Vec<folio_project_model::ExternalRequirement>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanError {
    MissingSource(String),
    InvalidArtifact(String),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingSource(script) => write!(f, "selected script {script} has no source path"),
            Self::InvalidArtifact(path) => {
                write!(f, "artifact name cannot be represented safely: {path}")
            },
        }
    }
}

impl std::error::Error for PlanError {}

/// Plan only resolver-selected scripts owned by the current workspace.
///
/// # Errors
/// Returns an error for invalid selection or unsafe artifact paths.
///
/// # Panics
/// Panics if the build identity cannot be serialized.
pub fn project_plan(project: &ResolvedProject) -> Result<ProjectPlan, PlanError> {
    let metadata = project.metadata();
    let target = project.context().target;
    let package = &metadata.root;
    let roots = project.root_scripts();
    let mut scripts = Vec::with_capacity(roots.len());
    for selection in roots {
        let provider = &selection.selected;
        let path = provider
            .source_path
            .as_ref()
            .ok_or_else(|| PlanError::MissingSource(selection.script.clone()))?;
        // The provider preserves the PSC stem or the exact Reed primary declaration.
        let artifact_path = format!("{}.pex", provider.script);
        if !super::output::safe_artifact_name(&artifact_path) {
            return Err(PlanError::InvalidArtifact(artifact_path));
        }
        scripts.push(PlannedScript {
            script: selection.script.clone(),
            source_path: path.clone(),
            package: package.clone(),
            artifact_path,
        });
    }
    // Resolver selections are unique and sorted by script key. The manifest has one root.
    let version = folio_backend_pex::format_for(target.abi).pex_version();
    let unit = BuildUnit {
        id: super::output::unit_id(package, target.id()),
        package: package.clone(),
        target: target.id().to_owned(),
        format: format!(
            "pex-{}.{}-{}",
            version.major(),
            version.minor(),
            target.id()
        ),
        scripts,
    };
    Ok(ProjectPlan {
        schema: 5,
        root: package.clone(),
        output: metadata.output.clone(),
        units: vec![unit],
        external_requirements: metadata.external_requirements.clone(),
    })
}

#[cfg(test)]
mod tests;
