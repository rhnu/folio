//! Incremental syntax inputs and consistent, owned analysis views.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

use folio_diagnostics::Diagnostic;
use folio_format_declarations::DeclarationBundle;
use folio_hir::{Script, Type};
use folio_papyrus::{Declaration, LocatedDeclaration, PapyrusDialect, Parse};
use folio_source::{FileId, LineIndex, Revision, SourceSpan};
use salsa::Setter as _;

mod cache;
pub use cache::SingleFlight;
mod intrinsics;
mod semantic;
pub use intrinsics::{IntrinsicSignature, intrinsic_signature};

/// Visible semantic name with an optional real source definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionCandidate {
    pub symbol: folio_hir::Symbol,
    pub ty: Type,
    pub definition: Option<SourceSpan>,
}

/// An analysis request was abandoned before its result was published to the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalysisCancelled;

#[salsa::input]
struct SourceInput {
    #[returns(clone)]
    text: Arc<str>,
    #[returns(copy)]
    dialect: PapyrusDialect,
}

#[salsa::tracked]
fn parsed(db: &dyn salsa::Database, input: SourceInput) -> Arc<Parse> {
    let text = input.text(db);
    let parsed = folio_papyrus::parse(&text, input.dialect(db));
    tracing::trace!(
        errors = parsed.errors.len(),
        "analysis parse query executed"
    );
    Arc::new(parsed)
}

#[salsa::tracked]
fn located_declarations(
    db: &dyn salsa::Database,
    input: SourceInput,
) -> Arc<Vec<LocatedDeclaration>> {
    let parse = parsed(db, input);
    Arc::new(folio_papyrus::declarations(parse))
}

struct ActiveFile {
    input: SourceInput,
    revision: Revision,
    // Replacing an input retires this cell. Other files and policy changes
    // can share the immutable syntax results of the same source revision.
    view: OnceLock<Arc<ViewFile>>,
}

/// A full replacement or removal of one host-owned source input.
#[derive(Debug, Clone)]
pub enum InputEdit {
    Upsert {
        file: FileId,
        revision: Revision,
        text: Arc<str>,
        dialect: PapyrusDialect,
    },
    Remove {
        file: FileId,
        revision: Revision,
    },
}

impl InputEdit {
    fn file(&self) -> FileId {
        match *self {
            Self::Upsert { file, .. } | Self::Remove { file, .. } => file,
        }
    }

    fn revision(&self) -> Revision {
        match *self {
            Self::Upsert { revision, .. } | Self::Remove { revision, .. } => revision,
        }
    }
}

/// Invalid batches leave both active inputs and the Salsa database unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    DuplicateFile(FileId),
    UnknownFile(FileId),
    StaleRevision {
        file: FileId,
        current: Revision,
        proposed: Revision,
    },
    TextTooLarge(FileId),
}

/// Owns editable inputs; Salsa handles never cross this API boundary.
#[derive(Default)]
pub struct AnalysisHost {
    db: salsa::DatabaseImpl,
    active: BTreeMap<FileId, ActiveFile>,
    vacant_inputs: Vec<SourceInput>,
    last_revisions: BTreeMap<FileId, Revision>,
    generation: u64,
    external_declarations: Arc<semantic::ExternalDeclarations>,
    user_flags: Arc<Vec<folio_profiles::UserFlag>>,
    fill_missing_arguments: bool,
    view: OnceLock<AnalysisView>,
    previous: Option<Arc<cache::SingleFlight<semantic::Analysis>>>,
}

impl AnalysisHost {
    pub fn new() -> Self { Self::default() }

    /// Replaces the selected external API snapshots independently of editable files.
    pub fn set_external_declarations(&mut self, bundles: Vec<DeclarationBundle>) {
        self.set_shared_external_declarations(bundles.into_iter().map(Arc::new).collect());
    }

    /// Keep complete, resolver-selected APIs shared with the project snapshot.
    pub fn set_shared_external_declarations(&mut self, bundles: Vec<Arc<DeclarationBundle>>) {
        if self.external_declarations.bundles == bundles {
            return;
        }
        tracing::info!(
            bundles = bundles.len(),
            "replaced analysis external declarations"
        );
        self.external_declarations = Arc::new(semantic::ExternalDeclarations::new(bundles));
        self.generation += 1;
        self.view.take();
        self.previous = None;
    }

    /// Replaces available project-defined flags; source references remain explicit.
    pub fn set_user_flags(&mut self, flags: Vec<folio_profiles::UserFlag>) {
        if *self.user_flags == flags {
            return;
        }
        tracing::info!(flags = flags.len(), "replaced analysis user flags");
        self.user_flags = Arc::new(flags);
        self.generation += 1;
        self.view.take();
        self.previous = None;
    }

    /// Updates the project call policy used by all later analysis views.
    pub fn set_fill_missing_arguments(&mut self, enabled: bool) {
        if self.fill_missing_arguments != enabled {
            tracing::info!(enabled, "updated missing argument policy");
            self.fill_missing_arguments = enabled;
            self.generation += 1;
            self.view.take();
            self.previous = None;
        }
    }

    /// Replace one input in the next immutable view.
    ///
    /// # Errors
    /// Returns an input error if its revision does not advance or its text is too large.
    pub fn upsert(
        &mut self,
        file: FileId,
        revision: Revision,
        text: Arc<str>,
        dialect: PapyrusDialect,
    ) -> Result<(), InputError> {
        self.apply_batch([InputEdit::Upsert {
            file,
            revision,
            text,
            dialect,
        }])
    }

    /// Remove one input from later views.
    ///
    /// # Errors
    /// Returns an input error if its revision does not advance.
    pub fn remove(&mut self, file: FileId, revision: Revision) -> Result<(), InputError> {
        self.apply_batch([InputEdit::Remove { file, revision }])
    }

    /// Validates a complete project update before changing any input.
    ///
    /// # Errors
    /// Rejects duplicate file edits, stale revisions, or text exceeding parser limits.
    #[tracing::instrument(skip(self, edits), fields(generation = self.generation, phase = "analysis.update"))]
    pub fn apply_batch(
        &mut self,
        edits: impl IntoIterator<Item = InputEdit>,
    ) -> Result<(), InputError> {
        let edits = edits.into_iter().collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        for edit in &edits {
            let file = edit.file();
            if !seen.insert(file) {
                return Err(InputError::DuplicateFile(file));
            }
            if let Some(current) = self.last_revisions.get(&file)
                && edit.revision() <= *current
            {
                return Err(InputError::StaleRevision {
                    file,
                    current: *current,
                    proposed: edit.revision(),
                });
            }
            match edit {
                InputEdit::Remove { .. } if !self.active.contains_key(&file) => {
                    return Err(InputError::UnknownFile(file));
                },
                InputEdit::Upsert { text, .. } if text.len() > u32::MAX as usize => {
                    return Err(InputError::TextTooLarge(file));
                },
                _ => {},
            }
        }
        if edits.is_empty() {
            return Ok(());
        }
        tracing::debug!(count = edits.len(), "applying analysis input batch");
        let removed = self.retire_inputs(&edits);
        for edit in edits {
            let InputEdit::Upsert {
                file,
                revision,
                text,
                dialect,
            } = edit
            else {
                continue;
            };
            let input = if let Some(input) = self
                .active
                .get(&file)
                .map(|item| item.input)
                .or_else(|| self.vacant_inputs.pop())
            {
                if input.text(&self.db).as_ref() != text.as_ref() {
                    input.set_text(&mut self.db).to(text);
                }
                if input.dialect(&self.db) != dialect {
                    input.set_dialect(&mut self.db).to(dialect);
                }
                input
            } else {
                SourceInput::new(&self.db, text, dialect)
            };
            self.active.insert(
                file,
                ActiveFile {
                    input,
                    revision,
                    view: OnceLock::new(),
                },
            );
            self.last_revisions.insert(file, revision);
            tracing::debug!(?file, ?revision, "updated analysis source");
        }
        self.generation += 1;
        let old = self.view.take();
        if removed {
            self.previous = None;
        } else if let Some(old) = old
            && old.semantic.get().is_some()
        {
            // Keep at most one completed result. SingleFlight owns no source views.
            self.previous = Some(old.semantic);
        }
        tracing::info!(
            generation = self.generation,
            files = self.active.len(),
            "analysis inputs updated"
        );
        Ok(())
    }

    /// Remove first so additions in this batch can reuse the same Salsa slots.
    /// Salsa inputs outlive our map entries. Views retain only immutable results.
    fn retire_inputs(&mut self, edits: &[InputEdit]) -> bool {
        let first = self.vacant_inputs.len();
        for edit in edits {
            let InputEdit::Remove { file, revision } = edit else {
                continue;
            };
            let active = self.active.remove(file).expect("validated active file");
            self.vacant_inputs.push(active.input);
            self.last_revisions.insert(*file, *revision);
            tracing::debug!(?file, ?revision, "removed analysis source");
        }
        if self.vacant_inputs.len() == first {
            return false;
        }
        if self.active.is_empty() {
            self.vacant_inputs.clear();
            self.db = salsa::DatabaseImpl::default();
        } else {
            let empty: Arc<str> = Arc::from("");
            for &input in &self.vacant_inputs[first..] {
                input.set_text(&mut self.db).to(Arc::clone(&empty));
                // Replace the derived CST and declarations too. Displaced memo
                // values otherwise survive until a later database write.
                located_declarations(&self.db, input);
            }
            salsa::Database::trigger_lru_eviction(&mut self.db);
        }
        true
    }

    /// Materializes one coherent result set; it can outlive later host edits.
    #[tracing::instrument(skip(self), fields(generation = self.generation, phase = "analysis.query"))]
    pub fn view(&self) -> AnalysisView { self.view.get_or_init(|| self.materialize_view()).clone() }

    /// Retains complete semantic facts until an actual host input changes.
    fn materialize_view(&self) -> AnalysisView {
        let files = self
            .active
            .iter()
            .map(|(&file, active)| {
                let syntax = active.view.get_or_init(|| {
                    Arc::new(ViewFile {
                        revision: active.revision,
                        dialect: active.input.dialect(&self.db),
                        text: active.input.text(&self.db),
                        parse: Arc::clone(parsed(&self.db, active.input)),
                        lines: OnceLock::new(),
                        declarations: OnceLock::new(),
                        located: Arc::clone(located_declarations(&self.db, active.input)),
                    })
                });
                (file, Arc::clone(syntax))
            })
            .collect::<BTreeMap<_, _>>();
        tracing::debug!(
            generation = self.generation,
            files = files.len(),
            "materialized analysis view"
        );
        AnalysisView {
            generation: self.generation,
            files: Arc::new(files),
            external_declarations: Arc::clone(&self.external_declarations),
            user_flags: Arc::clone(&self.user_flags),
            fill_missing_arguments: self.fill_missing_arguments,
            semantic: Arc::new(cache::SingleFlight::default()),
            previous: self.previous.clone(),
        }
    }
}

struct ViewFile {
    revision: Revision,
    dialect: PapyrusDialect,
    text: Arc<str>,
    parse: Arc<Parse>,
    lines: OnceLock<Arc<LineIndex>>,
    declarations: OnceLock<Arc<Vec<Declaration>>>,
    located: Arc<Vec<LocatedDeclaration>>,
}

/// An immutable view of files and semantic facts at one update generation.
#[derive(Clone)]
pub struct AnalysisView {
    generation: u64,
    files: Arc<BTreeMap<FileId, Arc<ViewFile>>>,
    external_declarations: Arc<semantic::ExternalDeclarations>,
    user_flags: Arc<Vec<folio_profiles::UserFlag>>,
    fill_missing_arguments: bool,
    semantic: Arc<cache::SingleFlight<semantic::Analysis>>,
    previous: Option<Arc<cache::SingleFlight<semantic::Analysis>>>,
}

impl AnalysisView {
    /// Selected immutable API snapshots, including documentation and provenance.
    pub fn external_declarations(&self) -> &[Arc<DeclarationBundle>] {
        &self.external_declarations.bundles
    }

    /// Finds the selected external script using the checker's case-insensitive identity.
    pub fn external_script(&self, name: &str) -> Option<&folio_format_declarations::Script> {
        self.external_declarations.script(name)
    }

    pub fn user_flags(&self) -> &[folio_profiles::UserFlag] { &self.user_flags }

    pub fn fill_missing_arguments(&self) -> bool { self.fill_missing_arguments }

    /// Enumerates matching names through the checker's selected world and lookup precedence.
    /// The prefix is ASCII case insensitive; cancellation never returns partial candidates.
    /// Results follow normalized checker-name order, which is ASCII case-insensitive order
    /// for ordinary Papyrus identifiers.
    ///
    /// # Errors
    /// Returns `AnalysisCancelled` if the predicate requests cancellation.
    pub fn completion_candidates(
        &self,
        file: FileId,
        byte: usize,
        receiver: Option<&folio_hir::ExpressionFact>,
        prefix: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<CompletionCandidate>, AnalysisCancelled> {
        semantic::completion_candidates(self, file, byte, receiver, prefix, cancelled)
    }

    fn semantic(&self) -> &semantic::Analysis {
        self.semantic
            .warm(&|| false, || semantic::analyze_with_cancel(self, &|| false))
            .expect("non-cancellable analysis cannot be cancelled")
    }

    /// Computes semantic facts cooperatively and publishes only a complete result.
    ///
    /// Callers may then use `type_at`, `definition`, or `hir` against the warmed view.
    /// The predicate may be checked many times and should be inexpensive.
    ///
    /// # Errors
    /// Returns `AnalysisCancelled` when the predicate requests cancellation.
    pub fn try_warm_semantics(
        &self,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        self.semantic
            .warm(&cancelled, || {
                semantic::analyze_with_cancel(self, &cancelled)
            })
            .map(|_| ())
    }

    /// Build an isolated preview over existing file identities and policies.
    /// The preview has its own revisions and never updates the host. Reparse only
    /// replaced files, but bind the complete program independently for edit checks.
    /// Returns `None` on cancellation, unavailable inputs or unrepresentable sizes.
    pub fn preview(
        &self,
        replacements: BTreeMap<FileId, Arc<str>>,
        cancelled: impl Fn() -> bool,
    ) -> Option<Self> {
        let mut files = self.files.as_ref().clone();
        for (file, text) in replacements {
            if cancelled() || text.len() > u32::MAX as usize {
                return None;
            }
            let input = files.get_mut(&file)?;
            let dialect = input.dialect;
            let revision = Revision(input.revision.0.checked_add(1)?);
            let parse = Arc::new(folio_papyrus::parse(&text, dialect));
            let located = Arc::new(folio_papyrus::declarations(&parse));
            *input = Arc::new(ViewFile {
                revision,
                dialect,
                text,
                parse,
                located,
                lines: OnceLock::new(),
                declarations: OnceLock::new(),
            });
        }
        Some(Self {
            generation: self.generation.checked_add(1)?,
            files: Arc::new(files),
            external_declarations: Arc::clone(&self.external_declarations),
            user_flags: Arc::clone(&self.user_flags),
            fill_missing_arguments: self.fill_missing_arguments,
            semantic: Arc::new(cache::SingleFlight::default()),
            previous: None,
        })
    }

    pub fn generation(&self) -> u64 { self.generation }

    pub fn file_ids(&self) -> impl Iterator<Item = FileId> + '_ { self.files.keys().copied() }

    pub fn revision(&self, file: FileId) -> Option<Revision> {
        self.files.get(&file).map(|item| item.revision)
    }

    pub fn dialect(&self, file: FileId) -> Option<PapyrusDialect> {
        self.files.get(&file).map(|item| item.dialect)
    }

    pub fn text(&self, file: FileId) -> Option<&str> {
        self.files.get(&file).map(|item| item.text.as_ref())
    }

    /// Retain the exact text owned by this revision across query boundaries.
    pub fn shared_text(&self, file: FileId) -> Option<Arc<str>> {
        self.files.get(&file).map(|input| Arc::clone(&input.text))
    }

    /// Reuse the physical line starts for all diagnostics and editor positions.
    pub fn line_index(&self, file: FileId) -> Option<Arc<LineIndex>> {
        let input = self.files.get(&file)?;
        Some(Arc::clone(input.lines.get_or_init(|| {
            Arc::new(LineIndex::from_arc(Arc::clone(&input.text)))
        })))
    }

    pub fn parse(&self, file: FileId) -> Option<Arc<Parse>> {
        self.files.get(&file).map(|item| Arc::clone(&item.parse))
    }

    /// Materialize a location-free summary only for clients that need an owned list.
    pub fn declarations(&self, file: FileId) -> Option<Arc<Vec<Declaration>>> {
        let input = self.files.get(&file)?;
        let summary = input.declarations.get_or_init(|| {
            Arc::new(
                input
                    .located
                    .iter()
                    .map(|item| item.declaration.clone())
                    .collect(),
            )
        });
        Some(Arc::clone(summary))
    }

    pub fn located_declarations(&self, file: FileId) -> Option<Arc<Vec<LocatedDeclaration>>> {
        self.files.get(&file).map(|item| Arc::clone(&item.located))
    }

    /// Check the complete diagnostic set without copying it into an adapter.
    pub fn has_errors(&self) -> bool { self.semantic().has_errors() }

    /// Reports syntax and semantic problems for one editable source file.
    pub fn diagnostics(&self, file: FileId) -> Option<Vec<Diagnostic>> {
        self.files.get(&file)?;
        Some(self.semantic().file(file)?.diagnostics.clone())
    }

    /// Reports errors in external declarations without pretending they have a source `FileId`.
    pub fn project_diagnostics(&self) -> Vec<Diagnostic> {
        self.semantic().project_diagnostics.clone()
    }

    /// Inspect completed bindings without triggering semantic work on a cold view.
    pub fn cached_hir(&self, file: FileId) -> Option<&Arc<Script>> {
        Some(&self.semantic.get()?.file(file)?.script)
    }

    /// Returns a partial typed model even when sibling syntax or names are invalid.
    pub fn hir(&self, file: FileId) -> Option<Arc<Script>> {
        Some(Arc::clone(&self.semantic().file(file)?.script))
    }

    /// Finds the type of the smallest expression covering a UTF-8 byte offset.
    pub fn type_at(&self, file: FileId, offset: usize) -> Option<Type> {
        let analysis = self.semantic();
        analysis
            .file(file)?
            .script
            .expression_at(offset)
            .map(|(_, fact)| fact.ty.clone())
    }

    /// Finds a source definition for a bound name; external declarations have no local span.
    pub fn definition(&self, file: FileId, offset: usize) -> Option<SourceSpan> {
        let analysis = self.semantic();
        let script = &analysis.file(file)?.script;
        script
            .expressions()
            .filter_map(|(_, fact)| fact.binding.as_ref())
            .find(|binding| {
                binding.name.span.range.start <= offset && offset < binding.name.span.range.end
            })
            .and_then(|binding| binding.definition)
    }
}

#[cfg(test)]
mod tests;
