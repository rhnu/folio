//! Incremental syntax inputs and consistent, owned analysis views.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

use folio_diagnostics::Diagnostic;
use folio_format_declarations::DeclarationBundle;
use folio_hir::{Script, Type};
use folio_papyrus::{Declaration, LocatedDeclaration, PapyrusDialect, Parse};
pub use folio_profiles::SourceLanguage;
use folio_source::{FileId, LineIndex, Revision, SourceSpan};
use salsa::Setter as _;

mod cache;
pub use cache::SingleFlight;
mod intrinsics;
mod library;
mod semantic;
pub use intrinsics::{IntrinsicSignature, intrinsic_signature};
pub use library::{ReedModule, reed_modules};

/// Visible semantic name with an optional real source definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionCandidate {
    /// Original exact spelling or local import alias when distinct from the runtime name.
    pub spelling: Option<String>,
    /// Declaring owner and original function name for a receiver-style import.
    pub extension: Option<String>,
    pub symbol: folio_hir::Symbol,
    pub ty: Type,
    pub definition: Option<SourceSpan>,
}

/// A Reed event that can be implemented with the ordered parameters of its contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReedEvent {
    pub name: String,
    pub parameters: Vec<(String, Type)>,
}

/// A physical source occurrence, including names without executable expressions
/// (imports, type references, named arguments and implementation headers).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReedOccurrence {
    pub span: SourceSpan,
    pub symbol: folio_hir::Symbol,
    pub definition: Option<SourceSpan>,
    pub ty: Type,
    pub declaration: bool,
}

/// An analysis request was abandoned before its result was published to the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalysisCancelled;

#[salsa::input]
struct SourceInput {
    #[returns(clone)]
    source: SourceContent,
}

/// An editor can supply raw text or the exact Reed revision used in selection.
#[derive(Clone, Debug)]
pub enum SourceContent {
    Text(Arc<str>, SourceLanguage),
    ParsedReed(folio_reed::ParsedSource),
}

impl SourceContent {
    fn text(&self) -> &Arc<str> {
        match self {
            Self::Text(text, _) => text,
            Self::ParsedReed(source) => source.text(),
        }
    }

    fn language(&self) -> SourceLanguage {
        match self {
            Self::Text(_, language) => *language,
            Self::ParsedReed(_) => SourceLanguage::Reed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Syntax {
    Papyrus(Arc<Parse>),
    Reed(Arc<folio_reed::Parse>),
}

impl Syntax {
    fn new(text: &str, language: SourceLanguage) -> Self {
        match language {
            SourceLanguage::Papyrus(dialect) => {
                Self::Papyrus(Arc::new(folio_papyrus::parse(text, dialect)))
            },
            SourceLanguage::Reed => Self::Reed(Arc::new(folio_reed::parse(text))),
        }
    }

    fn located(&self) -> Arc<Vec<LocatedDeclaration>> {
        match self {
            Self::Papyrus(parse) => Arc::new(folio_papyrus::declarations(parse)),
            Self::Reed(_) => Arc::default(),
        }
    }
}

#[salsa::tracked]
fn parsed(db: &dyn salsa::Database, input: SourceInput) -> Syntax {
    match input.source(db) {
        SourceContent::Text(text, language) => Syntax::new(&text, language),
        SourceContent::ParsedReed(source) => Syntax::Reed(Arc::clone(source.tree())),
    }
}

#[salsa::tracked]
fn located_declarations(
    db: &dyn salsa::Database,
    input: SourceInput,
) -> Arc<Vec<LocatedDeclaration>> {
    parsed(db, input).located()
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
        source: SourceContent,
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
    reed_skse: bool,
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
        self.external_declarations = Arc::new(self.external_declarations.updated(bundles));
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

    /// Select Reed's SKSE helpers independently of the visible Papyrus APIs.
    pub fn set_reed_skse(&mut self, enabled: bool) {
        if self.reed_skse != enabled {
            tracing::info!(enabled, "updated Reed SKSE policy");
            self.reed_skse = enabled;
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
            source: SourceContent::Text(text, SourceLanguage::Papyrus(dialect)),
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
                InputEdit::Upsert { source, .. } if source.text().len() > u32::MAX as usize => {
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
                source,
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
                let old = input.source(&self.db);
                if old.language() != source.language() || old.text() != source.text() {
                    input.set_source(&mut self.db).to(source);
                }
                input
            } else {
                SourceInput::new(&self.db, source)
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
                input.set_source(&mut self.db).to(SourceContent::Text(
                    Arc::clone(&empty),
                    SourceLanguage::default(),
                ));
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
        let mut files = self
            .active
            .iter()
            .map(|(&file, active)| {
                let syntax = active.view.get_or_init(|| {
                    let source = active.input.source(&self.db);
                    Arc::new(ViewFile {
                        library: None,
                        revision: active.revision,
                        language: source.language(),
                        text: Arc::clone(source.text()),
                        syntax: parsed(&self.db, active.input).clone(),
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
        library::include(&mut files, self.reed_skse);
        AnalysisView {
            generation: self.generation,
            files: Arc::new(files),
            external_declarations: Arc::clone(&self.external_declarations),
            user_flags: Arc::clone(&self.user_flags),
            fill_missing_arguments: self.fill_missing_arguments,
            reed_skse: self.reed_skse,
            semantic: Arc::new(cache::SingleFlight::default()),
            previous: self.previous.clone(),
        }
    }
}

struct ViewFile {
    library: Option<&'static ReedModule>,
    revision: Revision,
    language: SourceLanguage,
    text: Arc<str>,
    syntax: Syntax,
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
    reed_skse: bool,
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

    pub fn reed_skse(&self) -> bool { self.reed_skse }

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
            if input.library.is_some() {
                return None;
            }
            let language = input.language;
            let revision = Revision(input.revision.0.checked_add(1)?);
            let syntax = Syntax::new(&text, language);
            let located = syntax.located();
            *input = Arc::new(ViewFile {
                library: None,
                revision,
                language,
                text,
                syntax,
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
            reed_skse: self.reed_skse,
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
        self.language(file).map(SourceLanguage::dialect)
    }

    pub fn language(&self, file: FileId) -> Option<SourceLanguage> {
        self.files.get(&file).map(|input| input.language)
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
        match &self.files.get(&file)?.syntax {
            Syntax::Papyrus(parse) => Some(Arc::clone(parse)),
            Syntax::Reed(_) => None,
        }
    }

    pub fn reed_parse(&self, file: FileId) -> Option<Arc<folio_reed::Parse>> {
        match &self.files.get(&file)?.syntax {
            Syntax::Reed(parse) => Some(Arc::clone(parse)),
            Syntax::Papyrus(_) => None,
        }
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
        Some(
            self.semantic()
                .diagnostics
                .get(&file)
                .cloned()
                .unwrap_or_default(),
        )
    }

    /// Reports errors in external declarations without pretending they have a source `FileId`.
    pub fn project_diagnostics(&self) -> Vec<Diagnostic> {
        self.semantic().project_diagnostics.clone()
    }

    /// A file-wide query is only unambiguous when all its fragments have the same owner.
    pub fn cached_hir(&self, file: FileId) -> Option<&Arc<Script>> {
        Some(&self.semantic.get()?.single(file)?.script)
    }

    pub fn hir(&self, file: FileId) -> Option<Arc<Script>> {
        Some(Arc::clone(&self.semantic().single(file)?.script))
    }

    /// Select an output unit by its runtime identity, never by the file stem.
    pub fn script(&self, name: &str) -> Option<Arc<Script>> {
        let analysis = self.semantic();
        let id = analysis.index.scripts.get(&name.to_ascii_lowercase())?;
        Some(Arc::clone(&analysis.units.get(id)?.script))
    }

    pub fn script_files(&self, name: &str) -> Vec<FileId> {
        let index = &self.semantic().index;
        index
            .scripts
            .get(&name.to_ascii_lowercase())
            .and_then(|owner| index.sources.get(owner))
            .map_or_default(|files| files.iter().copied().collect())
    }

    pub fn script_at(&self, file: FileId, offset: usize) -> Option<Arc<Script>> {
        let analysis = self.semantic();
        let id = analysis.index.at(file, offset)?;
        Some(Arc::clone(&analysis.units.get(&id)?.script))
    }

    /// Returns each logical owner once, even if the file reopens it several times.
    pub fn owners_in_file(&self, file: FileId) -> Vec<Arc<Script>> {
        let analysis = self.semantic();
        let mut seen = BTreeSet::new();
        analysis
            .index
            .parts
            .get(&file)
            .into_iter()
            .flatten()
            .filter(|part| seen.insert(part.owner))
            .filter_map(|part| analysis.units.get(&part.owner))
            .map(|unit| Arc::clone(&unit.script))
            .collect()
    }

    /// Read completed physical bindings without starting analysis on the editor thread.
    pub fn cached_reed_occurrences(&self, file: FileId) -> Option<&[ReedOccurrence]> {
        if self.language(file)? != SourceLanguage::Reed {
            return None;
        }
        Some(self.semantic.get()?.reed_occurrences(file))
    }

    /// Exact names, ordered by physical byte offset. Helpers copied for code generation
    /// do not introduce new source occurrences.
    pub fn reed_occurrences(&self, file: FileId) -> &[ReedOccurrence] {
        self.semantic().reed_occurrences(file)
    }

    /// Includes every selected Reed script, projected to its Papyrus interface.
    pub fn reed_exports(&self) -> Vec<folio_format_declarations::Script> {
        self.semantic().reed_exports()
    }

    /// Definition IDs are only valid within the view that produced them.
    pub fn definition_id(&self, span: SourceSpan) -> Option<folio_hir::DefId> {
        self.semantic().index.definition(span)
    }

    pub fn member(&self, id: folio_hir::DefId) -> Option<&folio_hir::MemberFact> {
        self.semantic()
            .units
            .get(&id.owner)?
            .script
            .members
            .get(id.member.0)
    }

    pub fn body(&self, id: folio_hir::DefId) -> Option<&folio_hir::Body> {
        let analysis = self.semantic();
        analysis
            .units
            .get(&id.owner)?
            .script
            .bodies
            .get(analysis.index.body(id)?)
    }

    /// Finds the type of the smallest expression covering a UTF-8 byte offset.
    pub fn type_at(&self, file: FileId, offset: usize) -> Option<Type> {
        if let Some(item) = self
            .reed_occurrences(file)
            .iter()
            .find(|item| item.span.range.start <= offset && offset < item.span.range.end)
        {
            return Some(item.ty.clone());
        }
        self.script_at(file, offset)?
            .expression_at(file, offset)
            .map(|(_, fact)| fact.ty.clone())
    }

    /// Finds a source definition for a bound name; external declarations have no local span.
    pub fn definition(&self, file: FileId, offset: usize) -> Option<SourceSpan> {
        if let Some(item) = self
            .reed_occurrences(file)
            .iter()
            .find(|item| item.span.range.start <= offset && offset < item.span.range.end)
        {
            return item.definition;
        }
        let script = self.script_at(file, offset)?;
        script
            .expressions()
            .filter_map(|(_, fact)| fact.binding.as_ref())
            .find(|binding| {
                binding.name.span.file == file
                    && binding.name.span.range.start <= offset
                    && offset < binding.name.span.range.end
            })
            .and_then(|binding| binding.definition)
    }
}

#[cfg(test)]
mod tests;
