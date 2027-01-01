//! Compile the experimental language directly into typed, source-mapped HIR.
//! The Papyrus namespace only sees the projection of exported signatures.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use folio_diagnostics::{Diagnostic, RelatedLocation};
use folio_format_declarations::MemberKind;
use folio_hir::{
    Binding, Body, BodyNodes, Constant, ConstantValue, DeclarationFact, ExprId, ExpressionFact,
    ExpressionKind, InlinePolicy, MemberFact, MemberId, MemberKind as HirMemberKind,
    MemberNamespace, NameRef, OwnerId, ParameterDefault, ParameterFact, ReceiverKind, Script,
    StateFact, Statement, Symbol, Type,
};
use folio_reed as ast;
use folio_source::{FileId, SourceSpan, TextRange};

use super::{
    Analysis, AnalysisCancelled, AnalysisView, MemberInfo, MemberTable, PropertyForm, ScriptInfo,
    UnitAnalysis, WorkingAnalysis, World, cancellation::checkpoint, diagnostic, key, nullable,
};
use crate::{ReedOccurrence, SourceLanguage};

mod bind;
mod constants;
mod contracts;
pub(super) mod editor;
mod exports;
mod incremental;
mod lookup;
mod modules;
mod named;
mod signatures;
mod specialize;
mod types;
pub(super) use modules::attach_modules;
use types::{assignable, base, check_type, display};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Access {
    Private,
    Public,
    Export,
}

impl Access {
    fn explicit(modifiers: &ast::Modifiers) -> Option<Self> {
        if modifiers.has("export") {
            Some(Self::Export)
        } else if modifiers.has("pub") {
            Some(Self::Public)
        } else if modifiers.has("private") {
            Some(Self::Private)
        } else {
            None
        }
    }

    fn visible(self, owner: &str, caller: &str) -> bool { self != Self::Private || owner == caller }

    /// Native bindings always use their published Papyrus name.
    fn declared(modifiers: &ast::Modifiers) -> Self {
        if modifiers.has("native") {
            Self::Export
        } else {
            Self::explicit(modifiers).unwrap_or(Self::Private)
        }
    }
}

/// Original names are exact. The symbol carries the collision-free name used
/// for dispatch and storage after the source-level access check.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    info: MemberInfo,
    symbol: Symbol,
    access: Access,
    read: Option<Access>,
    write: Option<Access>,
    inline: Option<InlinePolicy>,
    constant: Option<Constant>,
}

impl Entry {
    fn owner(&self) -> &str {
        match &self.symbol {
            Symbol::Member { script, .. }
            | Symbol::StateMember { script, .. }
            | Symbol::Enum { script, .. }
            | Symbol::Variant { script, .. }
            | Symbol::ModEvent { script, .. }
            | Symbol::Form { script, .. } => script,
            _ => unreachable!("only members enter the namespace"),
        }
    }

    fn runtime_name(&self) -> Option<&str> {
        match &self.symbol {
            Symbol::Member { name, .. } | Symbol::StateMember { name, .. } => Some(name),
            _ => None,
        }
    }

    fn runtime(&self) -> &str { self.runtime_name().expect("callable or property") }

    fn callable(&self) -> bool { self.info.kind.namespace() == MemberNamespace::Callable }

    fn extension_receiver(&self) -> Option<&Type> {
        if !self.info.global || self.info.kind != MemberKind::Function {
            return None;
        }
        self.info.parameters.first().map(|(_, ty, _)| ty)
    }

    fn external_callback(&self) -> bool {
        self.access == Access::Export && self.callable() && !self.info.global
    }

    /// SDK results already include selected reference contracts. Dynamic
    /// dispatch can run an unannotated override, even on a native base method.
    fn foreign_result(&self, receiver: Option<ReceiverKind>) -> bool {
        (self.info.native && self.info.definition.is_some())
            || (self.external_callback() && receiver != Some(ReceiverKind::Parent))
    }

    fn visible(&self, caller: &str) -> bool { self.access.visible(self.owner(), caller) }

    fn readable(&self, caller: &str) -> bool {
        self.read
            .is_some_and(|access| access.visible(self.owner(), caller))
    }

    fn writable(&self, caller: &str) -> bool {
        self.write
            .is_some_and(|access| access.visible(self.owner(), caller))
    }

    fn papyrus(owner: &ScriptInfo, member: &MemberInfo) -> Self {
        let mut entry = Self::papyrus_contract(owner, member);
        if entry.callable()
            && let Some(contract) = owner.nullability.get(&member.name)
        {
            if contract
                .result
                .is_some_and(|value| value.nullable == Some(false))
            {
                entry.info.ty = member.ty.clone();
            }
            for (name, ty, _) in &mut entry.info.parameters {
                if contract
                    .parameters
                    .get(name)
                    .is_some_and(|value| value.nullable == Some(false))
                {
                    *ty = base(ty).clone();
                }
            }
            // A non-null element promise describes the SDK boundary, not a
            // permanent invariant. Mutable object slots can be cleared later.
        }
        entry
    }

    /// An incoming Papyrus call may supply None even when outgoing Reed calls
    /// to the SDK require a value. Preserve nullable slots when implementing it.
    fn papyrus_contract(owner: &ScriptInfo, member: &MemberInfo) -> Self {
        let mut info = member.clone();
        // Unannotated Papyrus references may be None, including return values
        // from native functions and elements read from an object array.
        info.ty = types::foreign(&info.ty);
        for (_, ty, _) in &mut info.parameters {
            *ty = types::foreign(ty);
        }
        Self {
            symbol: Symbol::Member {
                script: owner.name.clone(),
                name: info.name.clone(),
                namespace: info.kind.namespace(),
            },
            access: Access::Export,
            read: info.property.readable().then_some(Access::Export),
            write: (!info.property.read_only()).then_some(Access::Export),
            inline: None,
            constant: None,
            info,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Import {
    Owner(String),
    Member(String, String),
}

/// A fragment can import the same extension spelling for different receiver types.
#[derive(Default, Eq, PartialEq)]
struct Imports {
    ordinary: BTreeMap<String, Import>,
    extensions: BTreeMap<String, Vec<(String, String)>>,
}

/// A value can hide a script qualifier before its signature or initializer
/// is available. A function with the same name still permits qualification.
#[derive(PartialEq, Eq)]
struct ReservedMember {
    access: Access,
    callable: bool,
}

#[derive(Default, PartialEq, Eq)]
struct Names {
    // Reserve source names before folding initializers. A later declaration
    // must shadow an import even if its value has not been evaluated yet.
    declared: BTreeMap<String, ReservedMember>,
    members: BTreeMap<String, Entry>,
    /// Library members whose selected SDK cannot satisfy the declaration or its body.
    unavailable: BTreeMap<String, String>,
    enums: BTreeMap<String, BTreeMap<String, Entry>>,
    forms: BTreeMap<String, named::FormLookup>,
    states: BTreeMap<(String, String), Entry>,
}

struct Unit {
    id: OwnerId,
    module: bool,
    span: SourceSpan,
    names: Names,
    /// Runtime dispatch names can differ from source names for both an
    /// internal method and each of its overrides and state implementations.
    runtime: HashMap<(String, String), String>,
    // Private return types are results of binding, never declaration inputs.
    inferred: HashMap<SourceSpan, Type>,
}

impl Unit {
    fn declaration(&self, state: Option<&str>, name: &str) -> Option<&Entry> {
        if let Some(state) = state {
            self.names.states.get(&(state.to_owned(), name.to_owned()))
        } else {
            self.names.members.get(name)
        }
    }

    fn runtime_entry(&self, state: Option<&str>, name: &str) -> Option<&Entry> {
        let source = self
            .runtime
            .get(&(state.unwrap_or_default().to_owned(), key(name)))?;
        self.declaration(state, source)
    }

    fn member(&self, name: &str) -> Option<Entry> {
        let mut entry = self.names.members.get(name)?.clone();
        if entry.info.ty == Type::Error
            && let Some(at) = entry.info.definition
            && let Some(ty) = self.inferred.get(&at)
        {
            entry.info.ty.clone_from(ty);
        }
        Some(entry)
    }
}

/// Fragment-specific imports and local validity ranges are retained for IDE
/// queries. They never leak into a sibling implementation.
#[derive(Default)]
pub(super) struct Catalog {
    pub(super) skse: bool,
    templates: HashMap<SourceSpan, specialize::Family>,
    units: BTreeMap<String, Unit>,
    scopes: HashMap<SourceSpan, Scope>,
    bodies: HashMap<SourceSpan, incremental::CachedBody>,
    facts: Facts,
}

struct Scope {
    owner: String,
    file: FileId,
    imports: Imports,
    /// Bodies cannot overlap. Preserve declaration order within a body for shadowing.
    locals: BTreeMap<usize, Arc<[ScopedLocal]>>,
}

/// A local shadows declarations throughout its lexical extent, even when it
/// cannot be written at an assignment site.
#[derive(Clone)]
struct ScopedLocal {
    scope: TextRange,
    declaration: ReedOccurrence,
    mutable: bool,
}

impl ScopedLocal {
    fn visible_at(&self, byte: usize) -> bool { self.scope.start <= byte && byte <= self.scope.end }
}

#[derive(Default, Clone)]
struct Facts {
    instances: BTreeMap<String, specialize::Instance>,
    labels: Vec<Label>,
    registrations: Vec<Registration>,
    occurrences: BTreeMap<FileId, Vec<ReedOccurrence>>,
    diagnostics: Vec<Diagnostic>,
}

/// A checked SKSE registration retains the callback operand even if its
/// declaration is still being typed. Named arguments may appear in either order.
#[derive(Clone)]
struct Registration {
    callback: SourceSpan,
    receiver: String,
    event: Option<Symbol>,
}

impl Facts {
    fn registration(&self, file: FileId, byte: usize) -> Option<&Registration> {
        self.registrations.iter().find(|site| {
            site.callback.file == file
                && (site.callback.range.start..=site.callback.range.end).contains(&byte)
        })
    }

    fn error(&mut self, at: SourceSpan, code: &str, message: impl Into<String>) {
        self.diagnostics.push(diagnostic(code, message, at));
    }

    fn conflict(
        &mut self,
        at: SourceSpan,
        code: &str,
        message: impl Into<String>,
        previous: Option<SourceSpan>,
    ) {
        let mut issue = diagnostic(code, message, at);
        if let Some(span) = previous {
            issue.related.push(RelatedLocation {
                span,
                message: "related declaration".into(),
            });
        }
        self.diagnostics.push(issue);
    }

    fn record(
        &mut self,
        at: SourceSpan,
        symbol: Symbol,
        ty: Type,
        definition: Option<SourceSpan>,
        declaration: bool,
    ) {
        self.occurrences
            .entry(at.file)
            .or_default()
            .push(ReedOccurrence {
                span: at,
                symbol,
                ty,
                definition,
                declaration,
            });
    }

    fn declare(&mut self, at: SourceSpan, symbol: Symbol, ty: Type) {
        self.record(at, symbol, ty, Some(at), true);
    }

    fn reference(&mut self, at: SourceSpan, entry: &Entry) {
        self.record(
            at,
            entry.symbol.clone(),
            entry.info.ty.clone(),
            entry.info.definition,
            false,
        );
    }

    fn merge(&mut self, other: Self) {
        self.instances.extend(other.instances);
        for (file, items) in other.occurrences {
            self.occurrences.entry(file).or_default().extend(items);
        }
        self.labels.extend(other.labels);
        self.registrations.extend(other.registrations);
        self.diagnostics.extend(other.diagnostics);
    }
}

fn span(file: FileId, range: TextRange) -> SourceSpan { SourceSpan { file, range } }

fn reference(file: FileId, name: &ast::Name) -> NameRef {
    NameRef {
        text: name.text.clone(),
        span: span(file, name.range),
    }
}

fn folded_spelling(name: &str) -> String {
    // Hex is injective even after ASCII folding. Use a reserved prefix so a
    // user-provided export cannot impersonate another owner's helper.
    use std::fmt::Write as _;
    let mut result = String::with_capacity(name.len() * 2);
    for byte in name.bytes() {
        write!(result, "{byte:02x}").expect("writing to a String");
    }
    result
}

fn owner_symbol(name: &str, module: bool) -> Symbol {
    Symbol::Script(if module {
        internal("module", name)
    } else {
        name.into()
    })
}

fn internal(owner: &str, name: &str) -> String {
    format!(
        "__reed_{}_{}",
        folded_spelling(owner),
        folded_spelling(name)
    )
}

#[derive(Clone, Copy)]
struct Part<'a> {
    file: FileId,
    embedded: bool,
    fragment: &'a ast::Fragment,
    owner: OwnerId,
}

impl Part<'_> {
    fn at(self, name: &ast::Name) -> SourceSpan { span(self.file, name.range) }

    fn name(&self) -> &str { &self.fragment.name.text }

    fn span(self) -> SourceSpan { span(self.file, self.fragment.range) }

    fn scope(self, world: &World) -> &Scope { &world.reed.scopes[&self.span()] }

    fn scope_mut(self, world: &mut World) -> &mut Scope {
        world
            .reed
            .scopes
            .get_mut(&self.span())
            .expect("collected fragment")
    }
}

#[derive(Clone, Copy)]
enum Implementation<'a> {
    Expression(&'a ast::Expr),
    Block(&'a ast::Block),
}

#[derive(Clone, Copy)]
struct Job<'a> {
    part: Part<'a>,
    id: MemberId,
    syntax: Implementation<'a>,
    infer: bool,
}

#[derive(Default)]
pub(super) struct Program<'a> {
    parts: Vec<Part<'a>>,
    templates: HashMap<SourceSpan, Job<'a>>,
    jobs: Vec<Job<'a>>,
}

impl<'a> Program<'a> {
    pub(super) fn collect(
        view: &'a AnalysisView,
        analysis: &mut WorkingAnalysis,
        world: &mut World,
        roots: &mut BTreeMap<OwnerId, String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, AnalysisCancelled> {
        let mut program = Self::default();
        world.reed.skse = view.reed_skse();
        let mut fragments = Vec::new();
        let mut facts = Facts::default();
        for (&file, source) in view.files.iter() {
            let crate::Syntax::Reed(parse) = &source.syntax else {
                continue;
            };
            checkpoint(cancelled)?;
            for error in &parse.errors {
                facts.error(
                    span(file, error.range),
                    "reed.syntax",
                    error.message.clone(),
                );
            }
            for (ordinal, fragment) in parse.fragments.iter().enumerate() {
                if !fragment.name.text.is_empty() {
                    fragments.push((OwnerId { file, ordinal }, fragment));
                }
            }
        }
        // The main declaration always precedes its implementations. Within
        // implementations the source text gives stable layout across file IDs.
        fragments.sort_by_key(|(id, f)| {
            (
                f.kind == ast::FragmentKind::Impl,
                view.reed_module(id.file).is_some(),
                f.name.text.as_str(),
                view.text(id.file)
                    .and_then(|text| text.get(f.range.start..f.range.end)),
            )
        });
        for (id, fragment) in fragments {
            checkpoint(cancelled)?;
            let name = &fragment.name.text;
            let file = id.file;
            let embedded = view.reed_module(file).is_some();
            // Project owners and selected SDK scripts have first claim to their
            // exact names, even when a built-in module is enabled.
            if embedded && world.owner(name).is_some() {
                continue;
            }
            let at = span(file, fragment.name.range);
            let owner = if fragment.kind == ast::FragmentKind::Impl {
                let Some(unit) = world.reed.units.get(name).filter(|unit| !unit.module) else {
                    facts.error(
                        at,
                        "reed.orphan-impl",
                        format!("impl {name} requires a Reed script declared in this project"),
                    );
                    continue;
                };
                facts.record(
                    at,
                    Symbol::Script(name.clone()),
                    Type::Script(name.clone()),
                    Some(unit.span),
                    false,
                );
                unit.id
            } else {
                if !declare_owner(world, analysis, roots, &mut facts, id, fragment) {
                    continue;
                }
                id
            };
            let location = span(file, fragment.range);
            analysis.index.link(owner, location);
            program.parts.push(Part {
                file,
                embedded,
                fragment,
                owner,
            });
            world.reed.scopes.insert(
                location,
                Scope {
                    owner: name.clone(),
                    file,
                    imports: Imports::default(),
                    locals: BTreeMap::new(),
                },
            );
        }
        world.reed.facts = facts;
        Ok(program)
    }
}

fn declare_owner(
    world: &mut World,
    analysis: &mut WorkingAnalysis,
    roots: &mut BTreeMap<OwnerId, String>,
    facts: &mut Facts,
    id: OwnerId,
    fragment: &ast::Fragment,
) -> bool {
    let name = &fragment.name.text;
    let file = id.file;
    let at = span(file, fragment.name.range);
    let module = fragment.kind == ast::FragmentKind::Module;
    if let Some(previous) = world.reed.units.get(name) {
        facts.conflict(
            at,
            "reed.duplicate-owner",
            format!("duplicate declaration of {name}"),
            Some(previous.span),
        );
        return false;
    }
    if let Some(previous) = world
        .scripts
        .sources
        .get(&key(name))
        .filter(|p| !module || p.name == *name)
    {
        facts.conflict(
            at,
            "semantic.duplicate-script",
            format!("duplicate script {name}"),
            previous.definition,
        );
        return false;
    }
    let mut script = Script {
        language: SourceLanguage::Reed,
        name: Some(reference(file, &fragment.name)),
        parent: fragment.parent.as_ref().map(|p| reference(file, p)),
        ..Script::default()
    };
    if fragment.modifiers.annotated("hidden") {
        script.flags.push("Hidden".into());
    }
    if fragment.modifiers.annotated("conditional") {
        script.flags.push("Conditional".into());
    }
    if !module {
        roots.insert(id, key(name));
        world.scripts.sources.insert(
            key(name),
            Arc::new(ScriptInfo {
                name: name.clone(),
                parent: fragment.parent.as_ref().map(|p| p.text.clone()),
                dialect: script.dialect,
                definition: Some(at),
                members: MemberTable::default(),
                state_names: BTreeMap::new(),
                nullability: BTreeMap::new(),
                states: BTreeMap::new(),
            }),
        );
    }
    facts.declare(at, owner_symbol(name, module), Type::Script(name.clone()));
    analysis.units.insert(
        id,
        UnitAnalysis {
            prior: None,
            script,
            diagnostics: Vec::new(),
        },
    );
    world.reed.units.insert(
        name.clone(),
        Unit {
            id,
            module,
            span: at,
            names: Names::default(),
            runtime: HashMap::new(),
            inferred: HashMap::new(),
        },
    );
    true
}

#[derive(Clone)]
struct Label {
    span: SourceSpan,
    function: SourceSpan,
    index: usize,
}

impl Catalog {
    fn inferred(&self, symbol: &Symbol, at: Option<SourceSpan>) -> Option<&Type> {
        let Symbol::Member { script, .. } = symbol else {
            return None;
        };
        self.units.get(script)?.inferred.get(&at?)
    }

    pub(super) fn module_owners(&self) -> impl Iterator<Item = (OwnerId, &str)> {
        self.units
            .iter()
            .filter(|(_, unit)| unit.module)
            .map(|(name, unit)| (unit.id, name.as_str()))
    }
}

impl Analysis {
    /// Resolve argument labels after the physical definition index is complete.
    /// The parameter symbol may use a backend-safe spelling distinct from the label.
    pub(super) fn resolve_labels(&mut self) {
        let facts = &mut self.world.reed.facts;
        for label in std::mem::take(&mut facts.labels) {
            let Some(id) = self.index.definition(label.function) else {
                continue;
            };
            let member = &self.units[&id.owner].script.members[id.member.0];
            let Some(parameter) = member.parameters.get(label.index) else {
                continue;
            };
            facts.record(
                label.span,
                Symbol::Parameter {
                    owner: Box::new(member.symbol.clone()),
                    name: parameter.name.clone(),
                },
                parameter.ty.clone(),
                Some(parameter.span),
                false,
            );
        }
        for items in facts.occurrences.values_mut() {
            items.sort_by_key(|item| (item.span.range.start, item.span.range.end));
            items.dedup();
        }
    }

    pub(crate) fn reed_occurrences(&self, file: FileId) -> &[ReedOccurrence] {
        self.world
            .reed
            .facts
            .occurrences
            .get(&file)
            .map_or(&[], Vec::as_slice)
    }
}

struct Owner {
    symbol: Symbol,
    definition: Option<SourceSpan>,
}

#[cfg(test)]
mod tests;
