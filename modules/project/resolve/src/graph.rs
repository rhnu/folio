//! Deterministic whole-script selection over a root and ordered leaf dependencies.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use folio_profiles::SourceLanguage;
use folio_project_model::{
    DependencyEdge, DependencyKind, ExternalRequirement, LoadedDependency, LoadedRoot, Metadata,
    PackageId, ResolvedPackage, ScriptProvider, ScriptSelection, SelectionReason, SourceId,
    SourceSpan,
};
use tracing::{debug, info, instrument};

pub const METADATA_SCHEMA: u32 = 9;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveError {
    pub kind: ResolveErrorKind,
    pub location: Option<Box<SourceSpan>>,
    pub related: Box<[SourceSpan]>,
    pub providers: Box<[ScriptProvider]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveErrorKind {
    DuplicateSource(String),
    InvalidRoot,
    InvalidDependency(String),
    ModuleSourceRequired(String),
    DuplicateDependencyAlias(String),
    MissingDependency(String),
    ProfileMismatch {
        dependency: String,
        expected: String,
        actual: String,
    },
    ScriptConflict(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let ResolveErrorKind::ModuleSourceRequired(name) = &self.kind {
            write!(f, "Reed dependency {name} accepts module declarations only")?;
        } else {
            write!(f, "{:?}", self.kind)?;
        }
        if let Some(location) = &self.location {
            write!(
                f,
                " at {}:{}..{}",
                location.source, location.start, location.end
            )?;
        }
        for provider in &self.providers {
            write!(
                f,
                "; provider {} ({})",
                provider.package.name,
                provider
                    .source_path
                    .as_deref()
                    .or_else(|| provider
                        .declaration
                        .as_ref()
                        .map(|location| location.carrier_path.as_str()))
                    .unwrap_or("unknown source")
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for ResolveError {}

/// Resolve each dependency occurrence in manifest order, followed by root sources.
///
/// # Errors
/// Returns an error for invalid root or dependency identities, profile mismatches, missing dependencies, or script conflicts.
///
/// # Panics
/// Panics if the internally collected provider set for a script is empty.
#[instrument(name = "dependency.resolve", skip_all, fields(package_id = %root.manifest.name, phase = "resolve"))]
pub fn resolve(
    root: &LoadedRoot,
    dependencies: &[LoadedDependency],
) -> Result<Metadata, ResolveError> {
    if root.source_id != SourceId::Project {
        return Err(error(ResolveErrorKind::InvalidRoot, None));
    }
    let manifest = &root.manifest;
    if dependencies.len() != manifest.dependencies.len() {
        return Err(error(
            ResolveErrorKind::MissingDependency(
                "dependency occurrence count does not match manifest".into(),
            ),
            None,
        ));
    }
    let root_id = PackageId {
        name: manifest.name.clone(),
        version: Some(manifest.version.clone()),
        source: SourceId::Project,
    };
    let mut resolved = resolve_dependencies(root, dependencies, &root_id)?;
    resolved.assign_sources(root, dependencies, &root_id)?;
    let selections = select_providers(resolved.providers)?;
    let metadata = Metadata {
        schema: METADATA_SCHEMA,
        root: root_id,
        target: manifest.compilation.target.id().into(),
        fill_missing_arguments: manifest.compilation.fill_missing_arguments,
        reed_skse: manifest.compilation.reed_skse,
        debug_info: manifest.compilation.debug_info,
        source: manifest.source_path.value.clone(),
        output: manifest.output_path.value.clone(),
        user_flags: manifest.compilation.user_flags.clone(),
        packages: resolved.packages,
        dependencies: resolved.edges,
        scripts: selections,
        external_requirements: resolved.requirements,
    };
    info!(
        script_count = metadata.scripts.len(),
        "project resolution complete"
    );
    Ok(metadata)
}

/// Dependency metadata accumulated before root providers receive final precedence.
struct DependencyResolution {
    providers: BTreeMap<String, Vec<ScriptProvider>>,
    packages: Vec<ResolvedPackage>,
    edges: Vec<DependencyEdge>,
    requirements: Vec<ExternalRequirement>,
}

impl DependencyResolution {
    /// Local modules keep their package identity. Only root scripts contribute providers.
    fn assign_sources(
        &mut self,
        root: &LoadedRoot,
        dependencies: &[LoadedDependency],
        root_id: &PackageId,
    ) -> Result<(), ResolveError> {
        let manifest = &root.manifest;
        let mut source_files = Vec::new();
        let modules: BTreeMap<_, _> = dependencies
            .iter()
            .enumerate()
            .filter(|(_, dep)| dep.kind == DependencyKind::Reed)
            .map(|(index, dep)| (dep.source_key.as_str(), index))
            .collect();
        for source in &root.source_files {
            if let Some(reed) = &source.reed
                && let Some(&index) = modules.get(reed.package_key.as_str())
            {
                if let Some(span) = &reed.runtime_fragment {
                    return Err(error(
                        ResolveErrorKind::ModuleSourceRequired(dependencies[index].name.clone()),
                        Some(SourceSpan {
                            source: source.path.clone(),
                            start: span.start,
                            end: span.end,
                        }),
                    ));
                }
                self.packages[index].source_files.push(source.path.clone());
                continue;
            }
            source_files.push(source.path.clone());
            for script in &source.scripts {
                let definition = script.name_range.as_ref().map(|range| SourceSpan {
                    source: source.path.clone(),
                    start: range.start,
                    end: range.end,
                });
                self.providers
                    .entry(script.name.to_ascii_lowercase())
                    .or_default()
                    .push(ScriptProvider {
                        script: script.name.clone(),
                        package: root_id.clone(),
                        definition,
                        declaration: None,
                        source_path: Some(source.path.clone()),
                    });
            }
        }
        for index in modules.into_values() {
            self.packages[index].source_files.sort();
        }
        source_files.sort();
        let mut languages = source_files.iter().map(|path| {
            match SourceLanguage::for_path(Path::new(path), manifest.compilation.dialect()) {
                SourceLanguage::Papyrus(_) => "papyrus",
                SourceLanguage::Reed => "reed",
            }
        });
        let first = languages.next().unwrap_or("papyrus");
        let language = languages
            .all(|language| language == first)
            .then(|| first.to_owned());
        self.packages.push(ResolvedPackage {
            id: root_id.clone(),
            source_root: Some(manifest.source_path.value.clone()),
            source_files,
            language,
            dialect: Some(manifest.compilation.dialect().as_str().into()),
        });
        Ok(())
    }
}

/// Validate ordered dependency occurrences and gather their API providers.
fn resolve_dependencies(
    root: &LoadedRoot,
    dependencies: &[LoadedDependency],
    root_id: &PackageId,
) -> Result<DependencyResolution, ResolveError> {
    let manifest = &root.manifest;
    let mut source_keys = BTreeSet::from([root.source_key.as_str()]);
    let mut aliases = BTreeSet::new();
    let mut providers = BTreeMap::<String, Vec<ScriptProvider>>::new();
    let mut resolved_packages = Vec::new();
    let mut edges = Vec::new();
    let mut requirements = Vec::new();
    let expected_profile = manifest.compilation.dialect().declaration_profile();
    info!(
        dependency_count = dependencies.len(),
        "resolving dependency occurrences"
    );
    for (index, (dependency, specification)) in
        dependencies.iter().zip(&manifest.dependencies).enumerate()
    {
        if !source_keys.insert(dependency.source_key.as_str()) {
            return Err(error(
                ResolveErrorKind::DuplicateSource(dependency.source_key.clone()),
                Some(dependency.declaration.clone()),
            ));
        }
        if !aliases.insert(dependency.name.as_str()) {
            return Err(error(
                ResolveErrorKind::DuplicateDependencyAlias(dependency.name.clone()),
                Some(dependency.declaration.clone()),
            ));
        }
        if dependency.name != specification.name.value
            || dependency.kind != specification.kind
            || (dependency.kind == DependencyKind::Reed
                && (!manifest.experimental.reed || !dependency.scripts.is_empty()))
            || dependency.declared_path != specification.path.value
            || !matches!(&dependency.source_id, SourceId::Dependency { index: occurrence, kind, path, .. }
                if *occurrence == index && *kind == dependency.kind && path == &dependency.declared_path)
        {
            return Err(error(
                ResolveErrorKind::InvalidDependency(dependency.name.clone()),
                Some(dependency.declaration.clone()),
            ));
        }
        if dependency.profile != expected_profile {
            return Err(error(
                ResolveErrorKind::ProfileMismatch {
                    dependency: dependency.name.clone(),
                    expected: expected_profile.into(),
                    actual: dependency.profile.clone(),
                },
                Some(dependency.declaration.clone()),
            ));
        }
        let id = PackageId {
            name: dependency.name.clone(),
            version: None,
            source: dependency.source_id.clone(),
        };
        edges.push(DependencyEdge {
            from: root_id.clone(),
            to: id.clone(),
            kind: dependency.kind,
            declared_path: dependency.declared_path.clone(),
            declaration: dependency.declaration.clone(),
        });
        let reed = dependency.kind == DependencyKind::Reed;
        resolved_packages.push(ResolvedPackage {
            id: id.clone(),
            source_root: reed.then(|| dependency.declared_path.clone()),
            source_files: Vec::new(),
            language: Some(if reed { "reed" } else { "papyrus" }.into()),
            dialect: Some(manifest.compilation.dialect().as_str().into()),
        });
        if reed {
            continue;
        }
        requirements.push(ExternalRequirement {
            package: id.clone(),
            target: manifest.compilation.target.id().into(),
            abi: dependency.profile.clone(),
            reason: "dependency API requires an external runtime".into(),
        });
        for script in dependency.scripts.iter() {
            providers
                .entry(script.name.to_ascii_lowercase())
                .or_default()
                .push(ScriptProvider {
                    script: script.name.clone(),
                    package: id.clone(),
                    definition: None,
                    declaration: Some(script.location.clone()),
                    source_path: None,
                });
        }
    }
    Ok(DependencyResolution {
        providers,
        packages: resolved_packages,
        edges,
        requirements,
    })
}

/// Select whole scripts only after checking for repeated provider identities.
fn select_providers(
    providers: BTreeMap<String, Vec<ScriptProvider>>,
) -> Result<Vec<ScriptSelection>, ResolveError> {
    let mut selections = Vec::new();
    for (script, choices) in providers {
        let mut identities = BTreeSet::new();
        if choices
            .iter()
            .any(|provider| !identities.insert(&provider.package))
        {
            let mut locations = choices
                .iter()
                .filter_map(|provider| provider.definition.clone());
            let mut issue = error(ResolveErrorKind::ScriptConflict(script), locations.next());
            issue.related = locations.collect();
            issue.providers = choices.into_boxed_slice();
            return Err(issue);
        }
        let selected = choices.last().expect("script has a provider").clone();
        let reason = if choices.len() == 1 {
            SelectionReason::SoleProvider
        } else {
            SelectionReason::DependencyOrder
        };
        debug!(script, selected_dependency = %selected.package.name, provider_count = choices.len(), ?reason, "selected script provider");
        selections.push(ScriptSelection {
            script,
            selected,
            providers: choices,
            reason,
        });
    }
    Ok(selections)
}

fn error(kind: ResolveErrorKind, location: Option<SourceSpan>) -> ResolveError {
    ResolveError {
        kind,
        location: location.map(Box::new),
        related: Box::new([]),
        providers: Box::new([]),
    }
}

#[cfg(test)]
mod tests;
