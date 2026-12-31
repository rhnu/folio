//! Project source projection into the shared, in-memory analysis host.

pub mod check;
pub mod execute;
pub mod fingerprint;
pub mod output;
pub mod patch;
pub mod plan;

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use folio_analysis::{AnalysisHost, AnalysisView, InputEdit, InputError, SourceContent};
use folio_diagnostics::{Diagnostic, Severity};
use folio_format_declarations::DeclarationBundle;
use folio_papyrus::{Declaration, PapyrusDialect};
use folio_profiles::SourceLanguage;
use folio_project_model::SourceId;
use folio_project_resolve::ResolvedProject;
use folio_source::{FileId, Revision, SourceSpan, TextRange};

/// One resolver-loaded source and its explicit language setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSource {
    pub package_key: String,
    pub canonical_path: PathBuf,
    pub display_path: String,
    pub script_candidate: String,
    pub dialect: PapyrusDialect,
    pub text: Arc<str>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SourceKey {
    package_key: String,
    canonical_path: PathBuf,
}

impl ProjectSource {
    #[must_use]
    pub fn language(&self) -> SourceLanguage {
        SourceLanguage::for_path(&self.canonical_path, self.dialect)
    }

    fn key(&self) -> SourceKey {
        SourceKey {
            package_key: self.package_key.clone(),
            canonical_path: self.canonical_path.clone(),
        }
    }

    fn edit(
        &self,
        project: Option<&ResolvedProject>,
        file: FileId,
        revision: Revision,
        text: &Arc<str>,
    ) -> InputEdit {
        let source = if let Some(source) =
            project.and_then(|project| project.reed_source(&self.canonical_path))
        {
            debug_assert_eq!(source.text(), text);
            SourceContent::ParsedReed(source.clone())
        } else {
            SourceContent::Text(Arc::clone(text), self.language())
        };
        InputEdit::Upsert {
            file,
            revision,
            source,
        }
    }
}

/// Selected root sources and visible declarations for one provider graph.
pub struct SelectedInputs {
    pub sources: Vec<ProjectSource>,
    pub declarations: Vec<Arc<DeclarationBundle>>,
}

/// Project only whole-script selections. A missing selected API is a failed load.
///
/// # Errors
/// Returns an error if a selection has no matching input.
pub fn selected_inputs(project: &ResolvedProject) -> Result<SelectedInputs, ProjectionError> {
    let sources = selected_root_sources(project)?;
    let loaded = project.loaded();
    let mut declarations = Vec::new();
    for (index, package) in loaded.dependencies.iter().enumerate() {
        let count = project.dependency_script_count(index);
        if count == 0 {
            continue;
        }
        let bundle = loaded
            .declaration_bundles
            .get(&package.source_key)
            .ok_or_else(|| ProjectionError::MissingDeclaration(package.source_key.clone()))?;
        declarations.push(selected_bundle(project, index, bundle, count)?);
    }
    Ok(SelectedInputs {
        sources,
        declarations,
    })
}

/// A caller-built project can disagree with its provider table. Verify the
/// selected identities even when the counts suggest that the whole API won.
fn selected_bundle(
    project: &ResolvedProject,
    index: usize,
    bundle: &Arc<DeclarationBundle>,
    count: usize,
) -> Result<Arc<DeclarationBundle>, ProjectionError> {
    let complete = bundle.scripts.len() == count;
    let captured = project.captured_api_digest(index).is_some();
    if complete {
        let providers = &project.loaded().dependencies[index].scripts;
        // Resolution already established unique names in this occurrence.
        // Editor snapshots normally retain the declaration order as well.
        if captured
            || (providers.len() == count
                && providers
                    .iter()
                    .zip(&bundle.scripts)
                    .all(|(provider, script)| provider.name.eq_ignore_ascii_case(&script.name)))
        {
            return Ok(Arc::clone(bundle));
        }
    }

    let mut scripts = Vec::with_capacity(if complete { 0 } else { count });
    let mut seen = BTreeSet::new();
    for script in &bundle.scripts {
        if let Some(name) = selected_declaration(project, index, &script.name) {
            if !captured && !seen.insert(name) {
                return Err(ProjectionError::MissingSelectedProvider);
            }
            if !complete {
                scripts.push(script.clone());
            }
        }
    }
    if !captured && seen.len() != count {
        return Err(ProjectionError::MissingSelectedProvider);
    }
    if complete {
        return Ok(Arc::clone(bundle));
    }
    Ok(Arc::new(DeclarationBundle {
        format: bundle.format.clone(),
        schema: bundle.schema,
        profile: bundle.profile.clone(),
        origin: bundle.origin.clone(),
        scripts,
    }))
}

fn selected_declarations(project: &ResolvedProject) -> impl Iterator<Item = (usize, &str)> {
    project.metadata().scripts.iter().filter_map(|selection| {
        let SourceId::Dependency { index, .. } = selection.selected.package.source else {
            return None;
        };
        Some((index, selection.script.as_str()))
    })
}

/// Share the resolver's canonical name and provider decision between projection and hashing.
fn selected_declaration<'a>(
    project: &'a ResolvedProject,
    index: usize,
    name: &str,
) -> Option<&'a str> {
    let selection = project.script_selection(name)?;
    match selection.selected.package.source {
        SourceId::Dependency {
            index: provider, ..
        } if provider == index => Some(&selection.script),
        _ => None,
    }
}

/// Validate root and module membership even when the selected SDK projection was reused.
fn selected_root_sources(project: &ResolvedProject) -> Result<Vec<ProjectSource>, ProjectionError> {
    let loaded = project.loaded();
    // Selection is by script, projection is by file. A module-only or impl-only
    // file still owns diagnostics and contributes executable code to its callers.
    let mut paths: BTreeSet<_> = loaded
        .root
        .source_files
        .iter()
        .map(|source| {
            (
                source
                    .reed
                    .as_ref()
                    .map_or(loaded.root_key.as_str(), |reed| reed.package_key.as_str()),
                source.path.as_str(),
            )
        })
        .collect();
    if paths.len() != loaded.root.source_files.len() {
        return Err(ProjectionError::MissingSelectedProvider);
    }
    let mut sources = Vec::with_capacity(paths.len());
    for input in &loaded.source_inputs {
        if input.package_key != loaded.root_key
            && !loaded.dependencies.iter().any(|dep| {
                dep.kind == folio_project_model::DependencyKind::Reed
                    && dep.source_key == input.package_key
            })
        {
            return Err(ProjectionError::MissingPackage(input.package_key.clone()));
        }
        if !paths.remove(&(input.package_key.as_str(), input.display_path.as_str())) {
            return Err(ProjectionError::MissingSelectedProvider);
        }
        sources.push(ProjectSource {
            package_key: input.package_key.clone(),
            canonical_path: input.canonical_path.clone(),
            display_path: input.display_path.clone(),
            script_candidate: input.script_candidate.clone(),
            dialect: project.context().dialect(),
            text: Arc::clone(project.source_text(input)),
        });
    }
    if !paths.is_empty() {
        return Err(ProjectionError::MissingSelectedProvider);
    }
    Ok(sources)
}

/// Invalid projections leave the prior analysis inputs unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionError {
    MissingPackage(String),
    MissingSelectedProvider,
    MissingDeclaration(String),
    DuplicateSource { package: String, path: PathBuf },
    FileIdExhausted,
    RevisionExhausted(FileId),
    Input(InputError),
}

impl std::fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingPackage(package) => {
                write!(f, "no source package for loaded file in {package}")
            },
            Self::MissingSelectedProvider => {
                write!(f, "resolved script provider is missing from loaded inputs")
            },
            Self::MissingDeclaration(key) => {
                write!(f, "missing declaration bundle for {key}")
            },
            Self::DuplicateSource { package, path } => write!(
                f,
                "duplicate source {} in package {package}",
                path.display()
            ),
            Self::FileIdExhausted => write!(f, "analysis file ID space exhausted"),
            Self::RevisionExhausted(file) => {
                write!(f, "analysis revision space exhausted for {file:?}")
            },
            Self::Input(cause) => write!(f, "analysis input update failed: {cause:?}"),
        }
    }
}

impl std::error::Error for ProjectionError {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveSource {
    source: Arc<ProjectSource>,
    file: FileId,
    revision: Revision,
    header: OnceLock<Option<SourceIssue>>,
}

/// Source identity feedback derived from the shared analysis result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceIssue {
    MissingScriptHeader {
        file: FileId,
    },
    MultipleScriptHeaders {
        file: FileId,
        names: Vec<String>,
    },
    NameMismatch {
        file: FileId,
        candidate: String,
        declared: String,
    },
}

impl ActiveSource {
    fn header_issue(&self, analysis: &AnalysisView) -> Option<SourceIssue> {
        if self.source.language() == SourceLanguage::Reed {
            return None;
        }
        let file = self.file;
        let declarations = analysis.located_declarations(file);
        let mut names = declarations
            .iter()
            .flat_map(|items| items.iter())
            .filter_map(|item| match &item.declaration {
                Declaration::Script { name, .. } => Some(name),
                _ => None,
            });
        let Some(first) = names.next() else {
            return Some(SourceIssue::MissingScriptHeader { file });
        };
        if let Some(second) = names.next() {
            return Some(SourceIssue::MultipleScriptHeaders {
                file,
                names: [first, second].into_iter().chain(names).cloned().collect(),
            });
        }
        let candidate = &self.source.script_candidate;
        (!first.eq_ignore_ascii_case(candidate)).then(|| SourceIssue::NameMismatch {
            file,
            candidate: candidate.clone(),
            declared: first.clone(),
        })
    }
}

/// A coherent project view with stable source-to-file identity.
pub struct ProjectAnalysisView {
    pub analysis: AnalysisView,
    pub sources: BTreeMap<FileId, Arc<ProjectSource>>,
    pub issues: Vec<SourceIssue>,
}

impl ProjectAnalysisView {
    #[must_use]
    pub fn file_for(&self, package_key: &str, canonical_path: &Path) -> Option<FileId> {
        self.sources.iter().find_map(|(&file, source)| {
            (source.package_key == package_key && source.canonical_path == canonical_path)
                .then_some(file)
        })
    }

    /// Returns one coherent set of project and source diagnostics for CLI and IDE adapters.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let mut diagnostics = self.analysis.project_diagnostics();
        for file in self.analysis.file_ids() {
            if let Some(mut source_diagnostics) = self.analysis.diagnostics(file) {
                diagnostics.append(&mut source_diagnostics);
            }
        }
        for issue in &self.issues {
            let (file, code, message) = match issue {
                SourceIssue::MissingScriptHeader { file } => (
                    *file,
                    "SCRIPT001",
                    "missing ScriptName declaration".to_owned(),
                ),
                SourceIssue::MultipleScriptHeaders { file, names } => (
                    *file,
                    "SCRIPT002",
                    format!("multiple ScriptName declarations: {}", names.join(", ")),
                ),
                SourceIssue::NameMismatch {
                    file,
                    candidate,
                    declared,
                } => (
                    *file,
                    "SCRIPT003",
                    format!("script header {declared} does not match file name {candidate}"),
                ),
            };
            let range = self
                .analysis
                .located_declarations(file)
                .and_then(|items| {
                    items.iter().find_map(|item| {
                        matches!(item.declaration, Declaration::Script { .. }).then_some(item.range)
                    })
                })
                .unwrap_or(TextRange { start: 0, end: 0 });
            diagnostics.push(
                Diagnostic::new(code, Severity::Error, message).at(SourceSpan { file, range }),
            );
        }
        sort_diagnostics(&mut diagnostics);
        diagnostics
    }
}

fn sort_diagnostics(diagnostics: &mut [Diagnostic]) {
    diagnostics.sort_by(|left, right| {
        (
            left.primary.map(|span| span.file),
            left.primary.map(|span| span.range.start),
            &left.code,
        )
            .cmp(&(
                right.primary.map(|span| span.file),
                right.primary.map(|span| span.range.start),
                &right.code,
            ))
    });
}

/// Holds stable file IDs and projects each resolver revision into one analysis batch.
#[derive(Default)]
pub struct ProjectAnalysis {
    analysis: AnalysisHost,
    active: BTreeMap<SourceKey, ActiveSource>,
    known: BTreeMap<SourceKey, (FileId, Revision)>,
    next_file_id: u32,
    selected: Option<ResolvedProject>,
}

/// Ties one immutable analysis view to the manifest, overlays and SDK that produced it.
#[derive(Clone)]
pub struct ProjectSnapshot {
    project: ResolvedProject,
    view: Arc<ProjectAnalysisView>,
}

impl ProjectSnapshot {
    #[must_use]
    pub fn project(&self) -> &ResolvedProject { &self.project }

    #[must_use]
    pub fn view(&self) -> &Arc<ProjectAnalysisView> { &self.view }
}

/// API documentation and source positions matter to the IDE, even when PEX can be reused.
fn same_declarations(previous: &ResolvedProject, current: &ResolvedProject) -> bool {
    let old = previous.loaded();
    let new = current.loaded();
    previous.context().dialect() == current.context().dialect()
        && old.dependencies.len() == new.dependencies.len()
        && old
            .dependencies
            .iter()
            .zip(&new.dependencies)
            .all(|(left, right)| {
                if left.kind == folio_project_model::DependencyKind::Reed && right.kind == left.kind
                {
                    return true;
                }
                left.source_key == right.source_key
                    && left.source_id == right.source_id
                    && old
                        .declaration_bundles
                        .get(&left.source_key)
                        .zip(new.declaration_bundles.get(&right.source_key))
                        .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            })
        && selected_declarations(previous).eq(selected_declarations(current))
}

impl ProjectAnalysis {
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// The inputs already held by the analysis host, including an unpublished edit.
    #[must_use]
    pub fn selected_project(&self) -> Option<&ResolvedProject> { self.selected.as_ref() }

    /// Update root and SDK inputs before materializing the immutable view.
    ///
    /// # Errors
    /// Returns an error before changing analysis if selected providers cannot be projected.
    #[tracing::instrument(
        name = "project.analysis.sync",
        skip_all,
        fields(phase = "analysis.update")
    )]
    pub fn sync_project(
        &mut self,
        project: &ResolvedProject,
    ) -> Result<ProjectSnapshot, ProjectionError> {
        if self
            .selected
            .as_ref()
            .is_some_and(|old| std::ptr::eq(old.metadata(), project.metadata()))
        {
            self.update_texts(project)?;
        } else {
            let reuse = self
                .selected
                .as_ref()
                .is_some_and(|cached| same_declarations(cached, project));
            let (sources, declarations) = if reuse {
                (selected_root_sources(project)?, None)
            } else {
                let selected = selected_inputs(project)?;
                (selected.sources, Some(selected.declarations))
            };
            tracing::debug!(reuse, "selected declaration projection cache");
            self.apply_sources(sources, Some(project))?;
            if let Some(declarations) = declarations {
                self.analysis.set_shared_external_declarations(declarations);
            }
        }
        self.selected = Some(project.clone());
        let context = project.context();
        self.analysis.set_user_flags(context.user_flags.clone());
        self.analysis
            .set_fill_missing_arguments(context.fill_missing_arguments);
        self.analysis.set_reed_skse(context.reed_skse);
        Ok(ProjectSnapshot {
            project: project.clone(),
            view: Arc::new(self.source_view()),
        })
    }

    // Immutable selection identity guarantees the same paths, dialect and provider set.
    // Keep file IDs and avoid walking SDK scripts or rebuilding the active source map.
    fn update_texts(&mut self, project: &ResolvedProject) -> Result<(), ProjectionError> {
        let mut changes = Vec::new();
        for (key, active) in &self.active {
            let text = project
                .root_text(&key.canonical_path)
                .ok_or(ProjectionError::MissingSelectedProvider)?;
            if Arc::ptr_eq(text, &active.source.text) || **text == *active.source.text {
                continue;
            }
            let revision = Revision(
                active
                    .revision
                    .0
                    .checked_add(1)
                    .ok_or(ProjectionError::RevisionExhausted(active.file))?,
            );
            changes.push((key.clone(), active.file, revision, Arc::clone(text)));
        }
        self.analysis
            .apply_batch(changes.iter().map(|(key, file, revision, text)| {
                self.active[key]
                    .source
                    .edit(Some(project), *file, *revision, text)
            }))
            .map_err(ProjectionError::Input)?;
        tracing::debug!(changed = changes.len(), "updated selected root texts");
        for (key, file, revision, text) in changes {
            let active = self.active.get_mut(&key).expect("known active source");
            Arc::make_mut(&mut active.source).text = text;
            active.revision = revision;
            active.header.take();
            self.known.insert(key, (file, revision));
        }
        Ok(())
    }

    /// Pure source projection; no file access or duplicate parser is involved.
    #[tracing::instrument(
        name = "project.analysis.project",
        skip(self, sources),
        fields(phase = "analysis.update")
    )]
    /// # Errors
    /// Returns an error for duplicate source identities or sources that cannot be projected into the analysis session.
    ///
    /// # Panics
    /// Panics if an active source has no previously recorded revision.
    pub fn sync_sources(
        &mut self,
        sources: impl IntoIterator<Item = ProjectSource>,
    ) -> Result<ProjectAnalysisView, ProjectionError> {
        self.apply_sources(sources, None)?;
        if self.selected.take().is_some() {
            self.analysis.set_external_declarations(Vec::new());
            self.analysis.set_user_flags(Vec::new());
            self.analysis.set_fill_missing_arguments(false);
            self.analysis.set_reed_skse(false);
        }
        Ok(self.source_view())
    }

    fn apply_sources(
        &mut self,
        sources: impl IntoIterator<Item = ProjectSource>,
        project: Option<&ResolvedProject>,
    ) -> Result<(), ProjectionError> {
        let mut incoming = BTreeMap::new();
        for source in sources {
            match incoming.entry(source.key()) {
                Entry::Vacant(entry) => {
                    entry.insert(source);
                },
                Entry::Occupied(_) => {
                    return Err(ProjectionError::DuplicateSource {
                        package: source.package_key,
                        path: source.canonical_path,
                    });
                },
            }
        }
        let mut updates = Vec::new();
        let mut next_file_id = self.next_file_id;
        let mut next_active = BTreeMap::new();
        let mut edits = Vec::new();
        for (key, source) in incoming {
            let (file, previous_revision) = if let Some(&(file, revision)) = self.known.get(&key) {
                (file, Some(revision))
            } else {
                let file = FileId(next_file_id);
                next_file_id = next_file_id
                    .checked_add(1)
                    .ok_or(ProjectionError::FileIdExhausted)?;
                (file, None)
            };
            let previous = self.active.get(&key);
            let unchanged = previous.is_some_and(|old| {
                old.source.language() == source.language()
                    && (Arc::ptr_eq(&old.source.text, &source.text)
                        || old.source.text == source.text)
            });
            let revision = if unchanged {
                previous_revision.expect("active source has known revision")
            } else if let Some(previous) = previous_revision {
                Revision(
                    previous
                        .0
                        .checked_add(1)
                        .ok_or(ProjectionError::RevisionExhausted(file))?,
                )
            } else {
                Revision(1)
            };
            if !unchanged {
                edits.push(source.edit(project, file, revision, &source.text));
                updates.push((key.clone(), (file, revision)));
            }
            let active = match previous {
                Some(old)
                    if unchanged
                        && old.source.script_candidate == source.script_candidate
                        && old.source.display_path == source.display_path =>
                {
                    old.clone()
                },
                _ => ActiveSource {
                    source: Arc::new(source),
                    file,
                    revision,
                    header: OnceLock::new(),
                },
            };
            next_active.insert(key, active);
        }
        for (key, old) in &self.active {
            if !next_active.contains_key(key) {
                let revision = Revision(
                    old.revision
                        .0
                        .checked_add(1)
                        .ok_or(ProjectionError::RevisionExhausted(old.file))?,
                );
                edits.push(InputEdit::Remove {
                    file: old.file,
                    revision,
                });
                updates.push((key.clone(), (old.file, revision)));
            }
        }
        self.analysis
            .apply_batch(edits)
            .map_err(ProjectionError::Input)?;
        self.known.extend(updates);
        self.next_file_id = next_file_id;
        self.active = next_active;
        Ok(())
    }

    /// Collect source/header issues from the successfully updated analysis snapshot.
    fn source_view(&self) -> ProjectAnalysisView {
        let analysis = self.analysis.view();
        let mut issues = Vec::new();
        let source_map = self
            .active
            .values()
            .map(|source| {
                if let Some(issue) = source.header.get_or_init(|| source.header_issue(&analysis)) {
                    issues.push(issue.clone());
                }
                (source.file, Arc::clone(&source.source))
            })
            .collect::<BTreeMap<_, _>>();
        tracing::info!(
            files = source_map.len(),
            issues = issues.len(),
            generation = analysis.generation(),
            "project sources projected into analysis"
        );
        ProjectAnalysisView {
            analysis,
            sources: source_map,
            issues,
        }
    }
}

#[cfg(test)]
mod tests;
