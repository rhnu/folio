//! Serial project build orchestration. Semantic results are the sole compiler input.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use folio_diagnostics::{Diagnostic, Severity};
use folio_project_model::DependencyKind;
use folio_project_resolve::{ResolvedProject, io::LoadError};
use folio_source::FileId;
use tracing::{debug, info, warn};

use crate::{
    ProjectAnalysisView, ProjectSnapshot, check,
    fingerprint::{DecisionKey, command_fingerprint, unit_fingerprint},
    output::{
        self, CacheDecision, ExternalRecord, OutputError, PreparedArtifact, SuccessRecord,
        UnitRecord,
    },
    plan::{self, PlanError, ProjectPlan},
};

#[derive(Debug)]
pub enum BuildError {
    Plan(PlanError),
    Diagnostics(Vec<Diagnostic>),
    MissingSemantic(String),
    InvalidSelection(String),
    InputsChanged,
    VerifyInputs(Box<LoadError>),
    Output(OutputError),
    Cancelled,
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plan(cause) => write!(f, "build plan: {cause}"),
            Self::Diagnostics(items) => {
                write!(f, "build rejected with {} diagnostic(s)", items.len())
            },
            Self::MissingSemantic(script) => {
                write!(f, "no semantic model for selected script {script}")
            },
            Self::InvalidSelection(reason) => write!(f, "incomplete build selection: {reason}"),
            Self::InputsChanged => write!(
                f,
                "workspace or dependency snapshot changed before publication"
            ),
            Self::VerifyInputs(cause) => write!(f, "cannot verify build inputs: {cause}"),
            Self::Output(cause) => write!(f, "{cause}"),
            Self::Cancelled => write!(f, "build cancelled"),
        }
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plan(cause) => Some(cause),
            Self::VerifyInputs(cause) => Some(cause.as_ref()),
            Self::Output(cause) => Some(cause),
            _ => None,
        }
    }
}

impl From<OutputError> for BuildError {
    fn from(value: OutputError) -> Self { Self::Output(value) }
}

/// Only artifact generation retains Skyrim IR and target decisions after validation.
struct TargetPlan {
    project: ProjectPlan,
    scripts: BTreeMap<String, (FileId, folio_skyrim_ir::ValidatedScript)>,
    diagnostics: Vec<Diagnostic>,
}

impl TargetPlan {
    fn decision_keys<'a>(
        &'a self,
        view: &'a ProjectAnalysisView,
    ) -> Result<Vec<DecisionKey<'a>>, BuildError> {
        let mut decisions = Vec::new();
        for (name, (_, ir)) in &self.scripts {
            for decision in &ir.decisions {
                let source = view.sources.get(&decision.source.file).ok_or_else(|| {
                    BuildError::InvalidSelection(format!(
                        "target decision in {name} has no project source"
                    ))
                })?;
                decisions.push(DecisionKey::new(name, &source.display_path, decision));
            }
        }
        Ok(decisions)
    }

    fn matches_output(&self, previous: &SuccessRecord, command_key: &str) -> bool {
        previous.output == self.project.output
            && previous.units.len() == self.project.units.len()
            && previous
                .units
                .iter()
                .zip(&self.project.units)
                .all(|(record, planned)| {
                    record.unit_id == planned.id
                        && record.fingerprint == unit_fingerprint(command_key, planned)
                        && record.artifacts.len() == planned.scripts.len()
                        && record.artifacts.iter().zip(&planned.scripts).all(
                            |(artifact, script)| artifact.matches_script(script, &planned.format),
                        )
                })
    }
}

fn target_plan(
    snapshot: &ProjectSnapshot,
    cancelled: &dyn Fn() -> bool,
) -> Result<TargetPlan, BuildError> {
    let mut scripts = BTreeMap::new();
    let (project, diagnostics) = check::analyze(snapshot, cancelled, |script, file, ir| {
        scripts.insert(script.to_owned(), (file, ir));
    })?;
    if diagnostics
        .iter()
        .any(|issue| issue.severity == Severity::Error)
    {
        return Err(BuildError::Diagnostics(diagnostics));
    }
    Ok(TargetPlan {
        project,
        scripts,
        diagnostics,
    })
}

/// A completed command result and cache explanations.
pub struct BuildOutcome {
    pub success: SuccessRecord,
    pub cache_decisions: Vec<(String, CacheDecision)>,
    pub unchanged: bool,
    pub diagnostics: Vec<Diagnostic>,
}

/// PEX directory inputs must survive writes to the current and previous outputs.
fn pex_roots(project: &ResolvedProject) -> impl Iterator<Item = &Path> {
    project
        .loaded()
        .dependencies
        .iter()
        .filter(|dependency| dependency.kind == DependencyKind::Pex)
        .map(|dependency| dependency.canonical_path.as_path())
}

/// Recheck the physical selection separately from the API-based cache identity.
/// An edited input cannot authorize publication even if its new API hashes identically.
fn verify_current_inputs(
    project: &ResolvedProject,
    compiler_identity: &str,
    decisions: &[DecisionKey<'_>],
    command_key: &str,
) -> Result<(), BuildError> {
    let loaded = project.loaded();
    let Cow::Owned(current) = project
        .confirmed_disk()
        .map_err(|cause| BuildError::VerifyInputs(Box::new(cause)))?
    else {
        // Same immutable selection, compiler identity and target decisions.
        return Ok(());
    };
    if current.loaded().input_snapshots != loaded.input_snapshots
        || current.metadata().output != project.metadata().output
        || !pex_roots(&current).eq(pex_roots(project))
        || command_fingerprint(&current, compiler_identity, decisions) != command_key
    {
        return Err(BuildError::InputsChanged);
    }
    Ok(())
}

/// A command may publish only when every planned unit and artifact has a staged owner.
///
/// # Errors
/// Returns an error for cancellation or staged units and artifacts that differ from the plan.
///
/// # Panics
/// Panics if a planned package source identity cannot be serialized as JSON.
pub fn prepare_success(
    plan: &ProjectPlan,
    units: Vec<UnitRecord>,
    cancelled: bool,
) -> Result<SuccessRecord, BuildError> {
    if cancelled {
        return Err(BuildError::Cancelled);
    }
    if units.len() != plan.units.len() {
        return Err(BuildError::InvalidSelection(
            "build unit count differs from plan".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    for (planned, completed) in plan.units.iter().zip(&units) {
        if !seen.insert(&completed.unit_id)
            || planned.id != completed.unit_id
            || planned.package.name != completed.package
            || planned.package.version.as_deref() != Some(completed.package_version.as_str())
            || serde_json::to_value(&planned.package.source).expect("source identity serializes")
                != completed.package_source
            || planned.target != completed.target
            || planned.profile != completed.profile
            || completed.fingerprint.is_empty()
            || !output::safe_generation(&completed.generation, &completed.unit_id)
        {
            return Err(BuildError::InvalidSelection(format!(
                "unit {} differs from plan",
                planned.id
            )));
        }
        if planned.scripts.len() != completed.artifacts.len() {
            return Err(BuildError::InvalidSelection(format!(
                "artifact count differs for {}",
                planned.id
            )));
        }
        for (script, artifact) in planned.scripts.iter().zip(&completed.artifacts) {
            if !artifact.matches_script(script, &planned.format) {
                return Err(BuildError::InvalidSelection(format!(
                    "artifact {} differs from plan",
                    script.artifact_path
                )));
            }
        }
    }
    Ok(SuccessRecord {
        schema: 2,
        output: plan.output.clone(),
        units,
        external_requirements: plan
            .external_requirements
            .iter()
            .map(|requirement| ExternalRecord {
                package: requirement.package.name.clone(),
                package_version: requirement.package.version.clone(),
                package_source: serde_json::to_value(&requirement.package.source)
                    .expect("source identity serializes"),
                target: requirement.target.clone(),
                abi: requirement.abi.clone(),
                reason: requirement.reason.clone(),
            })
            .collect(),
    })
}

/// Execute each target task in stable order and publish only the complete command.
///
/// # Errors
/// Returns an error for cancellation, invalid inputs, compilation diagnostics, changed snapshots, or output publication failures.
///
/// # Panics
/// Panics if a build unit lacks its root package version or a package source identity cannot be serialized.
#[tracing::instrument(name = "project.build", skip_all, fields(package = %snapshot.project().metadata().root.name, target = snapshot.project().context().target.id(), revision = snapshot.view().analysis.generation()))]
pub fn build_project(
    snapshot: &ProjectSnapshot,
    compiler_identity: &str,
    cancelled: &AtomicBool,
) -> Result<BuildOutcome, BuildError> {
    let project = snapshot.project();
    let metadata = project.metadata();
    let project_root = Path::new(&project.loaded().root_key)
        .parent()
        .ok_or_else(|| BuildError::InvalidSelection("manifest has no parent directory".into()))?;
    if compiler_identity.is_empty() {
        return Err(BuildError::InvalidSelection(
            "compiler identity is required".into(),
        ));
    }
    let target = target_plan(snapshot, &|| cancelled.load(Ordering::Relaxed))?;
    if cancelled.load(Ordering::Relaxed) {
        return Err(BuildError::Cancelled);
    }
    let decisions = target.decision_keys(snapshot.view())?;
    let command_key = command_fingerprint(project, compiler_identity, &decisions);
    let (build_root, cache_root) = output::managed_paths(project_root)?;
    let pex_inputs = pex_roots(project).collect::<Vec<_>>();
    output::check_private_inputs(&build_root, &cache_root, &pex_inputs)?;
    let lock = output::BuildLock::acquire(&build_root)?;
    let prior = output::read_index(&build_root)?;
    if let output::IndexRead::Complete(previous) = &prior
        && target.matches_output(previous, &command_key)
        && output::verify_published(project_root, previous)?
    {
        verify_current_inputs(project, compiler_identity, &decisions, &command_key)?;
        // Carrier relocation can preserve the API and PEX while changing provenance.
        let success = prepare_success(
            &target.project,
            previous.units.clone(),
            cancelled.load(Ordering::Relaxed),
        )?;
        if success != *previous {
            output::publish(&build_root, &success)?;
            info!(output = %metadata.output, "refreshed source provenance for reused artifacts");
        }
        info!(output = %metadata.output, "workspace snapshot and published output unchanged");
        return Ok(BuildOutcome {
            success,
            cache_decisions: target
                .project
                .units
                .iter()
                .map(|unit| (unit.id.clone(), CacheDecision::Hit))
                .collect(),
            unchanged: true,
            diagnostics: target.diagnostics,
        });
    }
    let previous = match &prior {
        output::IndexRead::Missing => None,
        output::IndexRead::Complete(record) => Some(record),
        output::IndexRead::Incomplete(record) => {
            warn!(output = %record.output, "internal generation missing or damaged, rebuilding with recorded output ownership");
            Some(record)
        },
    };
    let mut generations = output::Generations::new(&lock, &build_root, &cache_root, previous);
    let context = BuildContext {
        view: snapshot.view(),
        debug_info: project.context().build.debug_info,
        target: &target,
        command_key: &command_key,
        cache_root: &cache_root,
        cancelled,
    };
    let mut units = Vec::new();
    let mut cache_decisions = Vec::new();
    for unit in &target.project.units {
        let (record, decision) = context.stage_unit(unit, &mut generations)?;
        units.push(record);
        cache_decisions.push((unit.id.clone(), decision));
    }
    let success = prepare_success(&target.project, units, cancelled.load(Ordering::Relaxed))?;
    verify_current_inputs(project, compiler_identity, &decisions, &command_key)?;
    if cancelled.load(Ordering::Relaxed) {
        return Err(BuildError::Cancelled);
    }
    output::publish_project(project_root, &build_root, previous, &success, &pex_inputs)?;
    generations.committed(&success);
    Ok(BuildOutcome {
        success,
        cache_decisions,
        unchanged: false,
        diagnostics: target.diagnostics,
    })
}

/// Shared immutable inputs used while generating and staging root build units.
struct BuildContext<'a> {
    view: &'a ProjectAnalysisView,
    debug_info: bool,
    target: &'a TargetPlan,
    command_key: &'a str,
    cache_root: &'a Path,
    cancelled: &'a AtomicBool,
}

impl BuildContext<'_> {
    /// Reuse a verified cache or emit artifacts, then stage one complete unit.
    fn stage_unit(
        &self,
        unit: &plan::BuildUnit,
        generations: &mut output::Generations<'_>,
    ) -> Result<(UnitRecord, CacheDecision), BuildError> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(BuildError::Cancelled);
        }
        let fingerprint = unit_fingerprint(self.command_key, unit);
        let expected = unit
            .scripts
            .iter()
            .map(|script| script.artifact_path.clone())
            .collect::<Vec<_>>();
        let (mut cache_decision, mut cached) =
            match output::read_cache(self.cache_root, &fingerprint, &expected) {
                Ok(value) => value,
                Err(cause) => {
                    warn!(package = %unit.package.name, %cause, "cache read failed; rebuilding");
                    (CacheDecision::Invalid("cache read failure"), Vec::new())
                },
            };
        if matches!(cache_decision, CacheDecision::Hit)
            && !cached
                .iter()
                .zip(&unit.scripts)
                .all(|(payload, script)| payload.record().matches_script(script, &unit.format))
        {
            cache_decision = CacheDecision::Invalid("artifact provenance");
            cached.clear();
        }
        debug!(package = %unit.package.name, target = %unit.target, fingerprint, decision = ?cache_decision, "cache decision");
        if matches!(cache_decision, CacheDecision::Invalid(_))
            && let Err(cause) = output::discard_cache(self.cache_root, &fingerprint, &expected)
        {
            warn!(package = %unit.package.name, %cause, "cache discard failed; continuing without cache");
        }
        let generated = if matches!(cache_decision, CacheDecision::Hit) {
            cached
        } else {
            let generated = self.generate_artifacts(unit)?;
            if let Err(cause) = output::write_cache(self.cache_root, &fingerprint, &generated) {
                warn!(package = %unit.package.name, %cause, "discardable cache write failed");
            }
            generated
        };
        let (generation, dir) = generations.create(&unit.id, expected)?;
        let (artifacts, contents): (Vec<_>, Vec<_>) = generated
            .into_iter()
            .map(PreparedArtifact::into_parts)
            .unzip();
        let record = UnitRecord {
            unit_id: unit.id.clone(),
            package: unit.package.name.clone(),
            package_version: unit
                .package
                .version
                .clone()
                .expect("build units belong to the versioned root"),
            package_source: serde_json::to_value(&unit.package.source)
                .expect("source identity serializes"),
            target: unit.target.clone(),
            profile: unit.profile.clone(),
            fingerprint,
            generation,
            artifacts,
        };
        output::write_generation_manifest(&dir, &record)?;
        for (artifact, bytes) in record.artifacts.iter().zip(contents) {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(BuildError::Cancelled);
            }
            output::write_artifact(&dir, &artifact.path, &bytes)?;
        }
        info!(package = %unit.package.name, target = %unit.target, artifacts = record.artifacts.len(), generation = %record.generation, "staged build unit");
        Ok((record, cache_decision))
    }

    /// Encode root scripts from validated Skyrim IR with deterministic metadata.
    fn generate_artifacts(
        &self,
        unit: &plan::BuildUnit,
    ) -> Result<Vec<PreparedArtifact>, BuildError> {
        let mut generated = Vec::with_capacity(unit.scripts.len());
        // Inline bodies and impl fragments can point into any source in this
        // revision. Share their text across all artifacts of the same unit.
        let mut options = folio_backend_pex::EmissionOptions {
            debug_info: self.debug_info,
            source_text: self
                .view
                .sources
                .iter()
                .map(|(&file, input)| (file, std::sync::Arc::clone(&input.text)))
                .collect(),
            ..Default::default()
        };
        for script in &unit.scripts {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(BuildError::Cancelled);
            }
            let (file, ir) = self
                .target
                .scripts
                .get(&script.script)
                .ok_or_else(|| BuildError::MissingSemantic(script.script.clone()))?;
            options
                .source_file_name
                .clone_from(&self.view.sources[file].display_path);
            let bytes =
                folio_backend_pex::emit_validated(ir, &options).map_err(BuildError::Diagnostics)?;
            generated.push(PreparedArtifact::pex(script, &unit.format, bytes));
        }
        Ok(generated)
    }
}

#[cfg(test)]
mod tests;
