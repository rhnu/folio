//! Pure, recoverable symbol and type analysis over one coherent input view.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use folio_diagnostics::{Diagnostic, RelatedLocation, Severity};
use folio_format_declarations::{MemberKind, Script as ExternalScript};
use folio_hir::{
    Binding, Body, BodyNodes, DeclarationFact, ExpressionFact, ExpressionKind, MemberFact,
    MemberKind as HirMemberKind, NameRef, OwnerId, ParameterDefault, ParameterFact, Script,
    StateFact, Statement, Symbol, Type,
};
use folio_papyrus::{
    Declaration, PapyrusDialect, SyntaxKind, SyntaxNode, SyntaxToken, is_expression, type_text,
};
use folio_source::{FileId, SourceSpan, TextRange};

use super::{AnalysisCancelled, AnalysisView};

pub(super) struct UnitAnalysis {
    // Unchanged declarations are borrowed until dependency checks decide
    // whether the body needs new bindings.
    prior: Option<Arc<Script>>,
    pub script: Script,
    pub diagnostics: Vec<Diagnostic>,
}

/// A unit can have many source parts, each retaining its original positions.
#[derive(Clone)]
pub(super) struct AnalyzedUnit {
    revision: folio_source::Revision,
    pub script: Arc<Script>,
    pub diagnostics: Vec<Diagnostic>,
    /// Successful Papyrus bodies share their lookup dependencies across edits.
    dependencies: std::sync::OnceLock<Arc<BTreeSet<String>>>,
}

mod index;
use index::DefinitionIndex;

pub(super) struct Analysis {
    pub(super) units: BTreeMap<OwnerId, AnalyzedUnit>,
    pub(super) index: DefinitionIndex,
    pub(super) diagnostics: BTreeMap<FileId, Vec<Diagnostic>>,
    roots: BTreeMap<OwnerId, String>,
    pub project_diagnostics: Vec<Diagnostic>,
    world: World,
}

struct WorkingAnalysis {
    units: BTreeMap<OwnerId, UnitAnalysis>,
    index: DefinitionIndex,
    diagnostics: BTreeMap<FileId, Vec<Diagnostic>>,
    pub project_diagnostics: Vec<Diagnostic>,
}

impl Analysis {
    pub(super) fn has_errors(&self) -> bool {
        self.project_diagnostics
            .iter()
            .chain(self.diagnostics.values().flatten())
            .any(|issue| issue.severity == Severity::Error)
    }

    pub fn single(&self, file: FileId) -> Option<&AnalyzedUnit> {
        self.units.get(&self.index.single(file)?)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MemberInfo {
    name: String,
    ty: Type,
    kind: MemberKind,
    parameters: Vec<(String, Type, ParameterDefault)>,
    global: bool,
    native: bool,
    property: PropertyForm,
    definition: Option<SourceSpan>,
}

/// Property declaration shape is distinct from access permissions and callable flags.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PropertyForm {
    NotProperty,
    Auto,
    AutoReadOnly,
    Manual { readable: bool, writable: bool },
}

impl PropertyForm {
    fn auto(&self) -> bool { matches!(self, Self::Auto | Self::AutoReadOnly) }

    fn readable(&self) -> bool {
        !matches!(
            self,
            Self::Manual {
                readable: false,
                ..
            }
        )
    }

    fn read_only(&self) -> bool {
        matches!(
            self,
            Self::AutoReadOnly
                | Self::Manual {
                    writable: false,
                    ..
                }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScriptInfo {
    dialect: PapyrusDialect,
    name: String,
    parent: Option<String>,
    definition: Option<SourceSpan>,
    members: MemberTable,
    /// Exact spelling and first name span, including empty states. Dependencies
    /// retain the spelling even when only a generated declaration is available.
    state_names: BTreeMap<String, Option<SourceSpan>>,
    /// Supplemental SDK facts are separate from Papyrus type identity and dispatch.
    nullability: BTreeMap<String, folio_format_declarations::Nullability>,
    states: BTreeMap<String, BTreeMap<String, MemberInfo>>,
}

/// Preserve the lexical namespace even when a carrier defines several kinds under one name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MemberTable {
    fields: BTreeMap<String, MemberInfo>,
    properties: BTreeMap<String, MemberInfo>,
    /// Runtime names occupied by properties outside the Papyrus source API.
    reserved_properties: BTreeSet<String>,
    callables: BTreeMap<String, MemberInfo>,
}

impl MemberTable {
    fn insert(&mut self, name: String, member: MemberInfo) {
        use folio_hir::MemberNamespace;
        let table = match member.kind.namespace() {
            MemberNamespace::Variable => &mut self.fields,
            MemberNamespace::Property => &mut self.properties,
            MemberNamespace::Callable => &mut self.callables,
        };
        table.insert(name, member);
    }

    fn in_namespace(&self, namespace: folio_hir::MemberNamespace) -> &BTreeMap<String, MemberInfo> {
        use folio_hir::MemberNamespace;
        match namespace {
            MemberNamespace::Variable => &self.fields,
            MemberNamespace::Property => &self.properties,
            MemberNamespace::Callable => &self.callables,
        }
    }

    fn get(&self, name: &str) -> Option<&MemberInfo> {
        self.fields
            .get(name)
            .or_else(|| self.properties.get(name))
            .or_else(|| self.callables.get(name))
    }

    fn values(&self) -> impl Iterator<Item = &MemberInfo> {
        self.fields
            .values()
            .chain(self.properties.values())
            .chain(self.callables.values())
    }
}

#[derive(Default)]
struct World {
    reed: reed::Catalog,
    scripts: ScriptTable,
    /// A parameter, accessor or duplicate can carry the diagnostic for the
    /// declaration retained during recovery by either frontend.
    signature_owners: HashMap<SourceSpan, SourceSpan>,
}

/// Only source signatures belong to this generation. A replacement member can
/// shadow an SDK entry here without mutating the shared declaration index.
#[derive(Default)]
struct ScriptTable {
    sources: BTreeMap<String, Arc<ScriptInfo>>,
    external: Arc<ExternalDeclarations>,
}

impl World {
    fn new(external: &Arc<ExternalDeclarations>) -> Self {
        Self {
            reed: reed::Catalog::default(),
            scripts: ScriptTable {
                sources: BTreeMap::new(),
                external: Arc::clone(external),
            },
            signature_owners: HashMap::new(),
        }
    }
}

fn key(name: &str) -> String { name.to_ascii_lowercase() }

/// Only references can hold `none`. Reed uses this for both indexed slots and array searches.
pub(super) fn nullable(ty: Type) -> Type {
    match ty {
        Type::Script(_) | Type::Array(_) => Type::Nullable(Box::new(ty)),
        _ => ty,
    }
}

fn state_runtime_intrinsic_type(name: &str) -> Option<Type> {
    crate::intrinsic_signature(name, None).map(|signature| signature.result)
}

fn span(file: FileId, node: &SyntaxNode) -> SourceSpan {
    let range = node.text_range();
    SourceSpan {
        file,
        range: TextRange {
            start: usize::from(range.start()),
            end: usize::from(range.end()),
        },
    }
}

fn token_span(file: FileId, token: &SyntaxToken) -> SourceSpan {
    let range = token.text_range();
    SourceSpan {
        file,
        range: TextRange {
            start: usize::from(range.start()),
            end: usize::from(range.end()),
        },
    }
}

fn name_token(node: &SyntaxNode, skip: &[&str]) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(rowan::NodeOrToken::into_token)
        .filter(|token| token.kind() == SyntaxKind::Ident)
        .find(|token| {
            !skip
                .iter()
                .any(|word| token.text().eq_ignore_ascii_case(word))
        })
}

fn enclosing_name(node: &SyntaxNode, kind: SyntaxKind, keyword: &str) -> Option<String> {
    let parent = node
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.kind() == kind)?;
    let mut saw_keyword = false;
    for token in parent
        .children_with_tokens()
        .take_while(|item| item.kind() != SyntaxKind::Block)
        .filter_map(rowan::NodeOrToken::into_token)
    {
        if token.kind() != SyntaxKind::Ident {
            continue;
        }
        if saw_keyword {
            return Some(token.text().to_string());
        }
        saw_keyword = token.text().eq_ignore_ascii_case(keyword);
    }
    None
}

fn diagnostic(code: &str, message: impl Into<String>, at: SourceSpan) -> Diagnostic {
    Diagnostic::new(code, Severity::Error, message).at(at)
}

/// Skyrim-compatible call padding uses the VM default for each concrete type.
fn missing_argument_literal(ty: &Type) -> Option<&'static str> {
    match ty {
        Type::Bool => Some("false"),
        Type::Int | Type::Enum { .. } => Some("0"),
        Type::Float => Some("0.0"),
        Type::String => Some("\"\""),
        Type::Script(_) | Type::Array(_) | Type::Nullable(_) => Some("None"),
        Type::Void | Type::Never | Type::None | Type::Error => None,
    }
}

fn source_declaration_node(
    view: &AnalysisView,
    file: FileId,
    range: TextRange,
) -> Option<SyntaxNode> {
    let parse = view.parse(file)?;
    let root = parse.syntax();
    let range = rowan::TextRange::new(
        u32::try_from(range.start).ok()?.into(),
        u32::try_from(range.end).ok()?.into(),
    );
    if !root.text_range().contains_range(range) {
        return None;
    }
    let element = root.covering_element(range);
    let node = match element {
        rowan::NodeOrToken::Node(node) => node,
        rowan::NodeOrToken::Token(token) => token.parent()?,
    };
    // A script-only file has the same extent as its declaration. The file
    // wrapper owns no name token and must never win the declaration lookup.
    node.ancestors()
        .take_while(|candidate| candidate != &root && candidate.text_range() == range)
        .last()
}

/// Body binding and isolated replacement compilation share the selected declarations.
struct Signatures<'a> {
    program: reed::Program<'a>,
    analysis: WorkingAnalysis,
    world: World,
    roots: BTreeMap<OwnerId, String>,
}

fn collect_signatures<'a>(
    view: &'a AnalysisView,
    cancelled: &dyn Fn() -> bool,
) -> Result<Signatures<'a>, AnalysisCancelled> {
    if cancelled() {
        return Err(AnalysisCancelled);
    }
    let mut analysis = WorkingAnalysis {
        units: BTreeMap::new(),
        index: DefinitionIndex::default(),
        diagnostics: BTreeMap::new(),
        project_diagnostics: Vec::new(),
    };
    let mut world = World::new(&view.external_declarations);
    let mut roots = BTreeMap::new();
    collect_source_scripts(view, cancelled, &mut analysis, &mut world, &mut roots)?;
    let mut program =
        reed::Program::collect(view, &mut analysis, &mut world, &mut roots, cancelled)?;
    for (&owner, name) in &roots {
        analysis.index.scripts.insert(name.clone(), owner);
    }
    collect_source_members(view, cancelled, &mut analysis, &mut world, &roots)?;
    program.signatures(view, &mut analysis, &mut world, cancelled)?;
    Ok(Signatures {
        program,
        analysis,
        world,
        roots,
    })
}

#[tracing::instrument(skip(view, cancelled), fields(generation = view.generation(), phase = "analysis.semantic"))]
pub(super) fn analyze_with_cancel(
    view: &AnalysisView,
    cancelled: &dyn Fn() -> bool,
) -> Result<Analysis, AnalysisCancelled> {
    let started = std::time::Instant::now();
    let Signatures {
        program,
        mut analysis,
        mut world,
        roots,
    } = collect_signatures(view, cancelled)?;
    program.bind(view, &mut analysis, &mut world, cancelled)?;
    let mut reusable = reuse::reusable_units(view, &analysis, &mut world, &roots, cancelled)?;
    let pending = reuse::pending_units(&roots, &reusable, &mut analysis, cancelled)?;
    export_inherited_members(&mut analysis, &world, &pending, cancelled)?;
    if !view.external_declarations.bundles.is_empty() {
        analysis
            .project_diagnostics
            .extend(world.validate_external(cancelled)?.iter().cloned());
    }
    validate_world(&world, &mut analysis, &pending, cancelled)?;
    for (&owner, script_key) in pending.iter() {
        let file = owner.file;
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        let Some(parse) = view.parse(file) else {
            continue;
        };
        let file_analysis = analysis
            .units
            .get_mut(&owner)
            .expect("roots only contains initialized source files");
        analyze_file(
            view,
            &world,
            file,
            script_key,
            &parse.syntax(),
            file_analysis,
            cancelled,
        )?;
    }
    reed::attach_modules(&mut analysis, &world, cancelled)?;
    export_referenced_members(&mut analysis, &world, &pending, cancelled)?;
    if cancelled() {
        return Err(AnalysisCancelled);
    }
    tracing::debug!(
        elapsed_us = started.elapsed().as_micros(),
        units = analysis.units.len(),
        external_scripts = world.scripts.external.len(),
        "semantic analysis complete"
    );
    let mut units = BTreeMap::new();
    for (owner, result) in analysis.units {
        let unit = reusable.remove(&owner).unwrap_or_else(|| AnalyzedUnit {
            revision: view
                .revision(owner.file)
                .expect("unit has a primary declaration"),
            // Target diagnostics are keyed by the identity of the final HIR.
            // A module body or source position change is visible in that HIR.
            script: view
                .completed()
                .and_then(|previous| previous.units.get(&owner))
                .filter(|unit| {
                    unit.script.language == crate::SourceLanguage::Reed
                        && *unit.script == result.script
                })
                .map_or_else(|| Arc::new(result.script), |old| Arc::clone(&old.script)),
            diagnostics: result.diagnostics,
            dependencies: std::sync::OnceLock::new(),
        });
        analysis.index.register(owner, &unit.script);
        for issue in &unit.diagnostics {
            let file = issue.primary.map_or(owner.file, |at| at.file);
            analysis
                .diagnostics
                .entry(file)
                .or_default()
                .push(issue.clone());
        }
        units.insert(owner, unit);
    }
    let mut result = Analysis {
        roots,
        units,
        index: analysis.index,
        diagnostics: analysis.diagnostics,
        project_diagnostics: analysis.project_diagnostics,
        world,
    };
    result.resolve_labels();
    Ok(result)
}

mod contracts;
mod exports;
mod member;
mod pipeline;
mod reed;
mod reuse;
use exports::{export_inherited_members, export_referenced_members};
use pipeline::{collect_source_members, collect_source_scripts};

#[derive(Clone)]
struct Local {
    ty: Type,
    symbol: Symbol,
    definition: SourceSpan,
}

struct Scope<'a> {
    world: &'a World,
    file: FileId,
    script: &'a ScriptInfo,
    member: &'a MemberFact,
    global: bool,
    state: Option<String>,
    imports: &'a [String],
    locals: BTreeMap<String, Local>,
    declared: Vec<String>,
    nodes: BodyNodes,
    diagnostics: &'a mut Vec<Diagnostic>,
    declarations: &'a mut Vec<DeclarationFact>,
    fill_missing_arguments: bool,
    cancelled: &'a dyn Fn() -> bool,
    interrupted: bool,
}

fn direct_expression(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children().find(|child| is_expression(child.kind()))
}

fn direct_expressions(node: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> + '_ {
    node.children().filter(|child| is_expression(child.kind()))
}

mod cancellation;
mod editor;
mod file;
mod scope;
mod world;
use contracts::{validate_external_defaults, validate_external_script, validate_world};
pub(super) use editor::completion_candidates;
use file::analyze_file;
use world::{
    assignable, castable, implicitly_convertible, known_type, lookup_callable_member,
    lookup_member, lookup_state_member, member_from_source, script_from_external,
    validate_external_initializers,
};
mod external;
pub(crate) use external::ExternalDeclarations;

#[cfg(test)]
mod tests;
