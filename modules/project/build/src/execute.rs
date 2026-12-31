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
    ProjectAnalysis, ProjectAnalysisView, ProjectSnapshot, ProjectionError, check,
    fingerprint::{self, DecisionKey, unit_fingerprint},
    output::{
        self, CacheDecision, ExternalRecord, OutputError, PreparedArtifact, SuccessRecord,
        UnitRecord,
    },
    plan::{self, PlanError, ProjectPlan},
};

/// Keep diagnostic locations bound to their original analysis revision.
pub struct BuildDiagnostics {
    pub snapshot: ProjectSnapshot,
    pub issues: Vec<Diagnostic>,
}

impl BuildDiagnostics {
    fn collect(snapshot: &ProjectSnapshot, issues: Vec<Diagnostic>) -> Option<Self> {
        (!issues.is_empty()).then(|| Self {
            snapshot: snapshot.clone(),
            issues,
        })
    }
}

impl std::fmt::Debug for BuildDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuildDiagnostics")
            .field("issues", &self.issues)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum BuildError {
    Plan(PlanError),
    Analysis(ProjectionError),
    Diagnostics(BuildDiagnostics),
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
            Self::Analysis(cause) => write!(f, "project analysis: {cause}"),
            Self::Diagnostics(items) => {
                write!(
                    f,
                    "build rejected with {} diagnostic(s)",
                    items.issues.len()
                )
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
            Self::Analysis(cause) => Some(cause),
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
                let file = decision.source.file;
                let source = view
                    .sources
                    .get(&file)
                    .map(|source| source.display_path.as_str())
                    .or_else(|| view.analysis.reed_module(file).map(|module| module.path))
                    .ok_or_else(|| {
                        BuildError::InvalidSelection(format!(
                            "target decision in {name} has no project source"
                        ))
                    })?;
                decisions.push(DecisionKey::new(name, source, decision));
            }
        }
        Ok(decisions)
    }
}

impl ProjectPlan {
    fn matches_output(&self, previous: &SuccessRecord, command_key: &str) -> bool {
        previous.output == self.output
            && previous.units.len() == self.units.len()
            && previous
                .units
                .iter()
                .zip(&self.units)
                .all(|(record, planned)| {
                    record.unit_id == planned.id
                        && record.fingerprint == unit_fingerprint(command_key, planned)
                        && record.artifacts.len() == planned.scripts.len()
                        && record.artifacts.iter().zip(&planned.scripts).all(
                            |(artifact, script)| artifact.matches_script(script, &planned.format),
                        )
                })
    }

    fn matches_clean_build(&self, previous: &SuccessRecord, inputs: &str) -> bool {
        let [unit] = previous.units.as_slice() else {
            return false;
        };
        unit.clean_decisions.as_deref().is_some_and(|decisions| {
            self.matches_output(previous, &fingerprint::command_key(inputs, decisions))
        })
    }

    /// Reuse only after checking both published files and physical inputs.
    /// A relocated declaration can preserve the API while changing provenance.
    fn reuse_verified(
        &self,
        previous: &SuccessRecord,
        build_root: &Path,
        cancelled: &AtomicBool,
        diagnostics: Option<BuildDiagnostics>,
    ) -> Result<BuildOutcome, BuildError> {
        let success = prepare_success(
            self,
            previous.units.clone(),
            cancelled.load(Ordering::Relaxed),
        )?;
        if success != *previous {
            output::publish(build_root, &success)?;
            info!(output = %self.output, "refreshed source provenance for reused artifacts");
        }
        info!(output = %self.output, "workspace snapshot and published output unchanged");
        Ok(BuildOutcome {
            success,
            cache_decisions: self
                .units
                .iter()
                .map(|unit| (unit.id.clone(), CacheDecision::Hit))
                .collect(),
            unchanged: true,
            diagnostics,
        })
    }
}

fn target_plan(
    snapshot: &ProjectSnapshot,
    prepared: Option<ProjectPlan>,
    cancelled: &dyn Fn() -> bool,
) -> Result<TargetPlan, BuildError> {
    let mut scripts = BTreeMap::new();
    let (project, diagnostics) =
        check::analyze(snapshot, prepared, cancelled, |script, file, ir| {
            scripts.insert(script.to_owned(), (file, ir));
        })?;
    if diagnostics
        .iter()
        .any(|issue| issue.severity == Severity::Error)
    {
        return Err(BuildError::Diagnostics(BuildDiagnostics {
            snapshot: snapshot.clone(),
            issues: diagnostics,
        }));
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
    pub diagnostics: Option<BuildDiagnostics>,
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
    inputs: &str,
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
        || fingerprint::input_key(&current, compiler_identity) != inputs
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
            || completed.recorded_profile.is_some()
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
#[tracing::instrument(name = "project.build", skip_all, fields(package = %project.metadata().root.name, target = project.context().target.id(), revision = tracing::field::Empty))]
pub fn build_project(
    project: &ResolvedProject,
    compiler_identity: &str,
    cancelled: &AtomicBool,
) -> Result<BuildOutcome, BuildError> {
    let project_root = Path::new(&project.loaded().root_key)
        .parent()
        .ok_or_else(|| BuildError::InvalidSelection("manifest has no parent directory".into()))?;
    if compiler_identity.is_empty() {
        return Err(BuildError::InvalidSelection(
            "compiler identity is required".into(),
        ));
    }
    if cancelled.load(Ordering::Relaxed) {
        return Err(BuildError::Cancelled);
    }
    let (build_root, cache_root) = output::managed_paths(project_root)?;
    let pex_inputs = pex_roots(project).collect::<Vec<_>>();
    output::check_private_inputs(&build_root, &cache_root, &pex_inputs)?;
    let lock = output::BuildLock::acquire(&build_root)?;
    // A damaged index forbids reuse and publication. Still report invalid
    // source diagnostics first, as a full target check would.
    let prior = output::read_index(&build_root);
    // Caller-assembled projects and editor overlays still need projection.
    let mut prepared = None;
    if let Ok(output::IndexRead::Complete(previous)) = &prior
        && project.is_disk_capture()
        && previous
            .units
            .first()
            .is_some_and(|unit| unit.clean_decisions.is_some())
    {
        let key = fingerprint::input_key(project, compiler_identity);
        let plan = plan::project_plan(project).map_err(BuildError::Plan)?;
        if plan.matches_clean_build(previous, &key)
            && output::verify_published(project_root, previous)?
        {
            debug!("reused verified target decisions before semantic analysis");
            verify_current_inputs(project, compiler_identity, &key)?;
            return plan.reuse_verified(previous, &build_root, cancelled, None);
        }
        prepared = Some((key, plan));
    }
    let snapshot = ProjectAnalysis::new()
        .sync_project(project)
        .map_err(BuildError::Analysis)?;
    tracing::Span::current().record("revision", snapshot.view().analysis.generation());
    let (inputs, plan) = prepared.unzip();
    let target = target_plan(&snapshot, plan, &|| cancelled.load(Ordering::Relaxed))?;
    if cancelled.load(Ordering::Relaxed) {
        return Err(BuildError::Cancelled);
    }
    let prior = prior?;
    let inputs = inputs.unwrap_or_else(|| fingerprint::input_key(project, compiler_identity));
    let decisions = fingerprint::decision_key(&target.decision_keys(snapshot.view())?);
    let command_key = fingerprint::command_key(&inputs, &decisions);
    if let output::IndexRead::Complete(previous) = &prior
        && target.project.matches_output(previous, &command_key)
        && output::verify_published(project_root, previous)?
    {
        verify_current_inputs(project, compiler_identity, &inputs)?;
        return target.project.reuse_verified(
            previous,
            &build_root,
            cancelled,
            BuildDiagnostics::collect(&snapshot, target.diagnostics),
        );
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
        snapshot: &snapshot,
        debug_info: project.context().debug_info,
        target: &target,
        command_key: &command_key,
        clean_decisions: (target.diagnostics.is_empty() && project.is_disk_capture())
            .then_some(&decisions),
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
    verify_current_inputs(project, compiler_identity, &inputs)?;
    if cancelled.load(Ordering::Relaxed) {
        return Err(BuildError::Cancelled);
    }
    output::publish_project(project_root, &build_root, previous, &success, &pex_inputs)?;
    generations.committed(&success);
    Ok(BuildOutcome {
        success,
        cache_decisions,
        unchanged: false,
        diagnostics: BuildDiagnostics::collect(&snapshot, target.diagnostics),
    })
}

/// Shared immutable inputs used while generating and staging root build units.
struct BuildContext<'a> {
    snapshot: &'a ProjectSnapshot,
    debug_info: bool,
    target: &'a TargetPlan,
    command_key: &'a str,
    clean_decisions: Option<&'a str>,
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
            recorded_profile: None,
            fingerprint,
            clean_decisions: self.clean_decisions.map(str::to_owned),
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
        // Scripts from one Reed file share the same physical line index.
        let view = self.snapshot.view();
        let mut options = folio_backend_pex::EmissionOptions {
            debug_info: self.debug_info,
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
                .clone_from(&view.sources[file].display_path);
            if self.debug_info {
                let lines = view
                    .analysis
                    .line_index(*file)
                    .expect("a lowered script has an analyzed primary source");
                options.source_lines = Some((*file, lines));
            }
            let bytes = folio_backend_pex::emit_validated(ir, &options).map_err(|mut issues| {
                issues.extend_from_slice(&self.target.diagnostics);
                crate::sort_diagnostics(&mut issues);
                BuildError::Diagnostics(BuildDiagnostics {
                    snapshot: self.snapshot.clone(),
                    issues,
                })
            })?;
            generated.push(PreparedArtifact::pex(script, &unit.format, bytes));
        }
        Ok(generated)
    }
}

#[cfg(test)]
mod tests;
