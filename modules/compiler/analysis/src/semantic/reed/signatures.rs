//! Collect all source contracts before binding any executable expression.
use super::{
    Access, AnalysisCancelled, Entry, Facts, HashSet, HirMemberKind, Implementation, Import,
    InlinePolicy, Job, MemberFact, MemberId, MemberInfo, MemberKind, MemberNamespace,
    ParameterDefault, ParameterFact, Part, Program, PropertyForm, Script, SourceSpan, StateFact,
    Symbol, Type, WorkingAnalysis, World, ast, check_type, checkpoint, constants, contracts,
    exports, internal, key, span,
};

mod fields;
mod functions;
mod properties;

impl World {
    pub(super) fn require_mod_events(&self, at: SourceSpan, facts: &mut Facts) -> bool {
        if !self.reed.skse {
            facts.error(
                at,
                "reed.skse-disabled",
                "module events require skse = true under [languages.reed]",
            );
        }
        self.reed.skse
    }
}

impl super::Catalog {
    pub(in super::super) fn signature_diagnostics(&self) -> &[super::Diagnostic] {
        &self.facts.diagnostics
    }
}

impl Program<'_> {
    pub(in super::super) fn signatures(
        &mut self,
        view: &super::AnalysisView,
        analysis: &mut WorkingAnalysis,
        world: &mut World,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let mut facts = std::mem::take(&mut world.reed.facts);
        for &part in &self.parts {
            checkpoint(cancelled)?;
            prepare_part(world, part, &mut facts);
        }
        self.enumerations(world, &mut facts, cancelled)?;
        self.constants(world, &mut facts, cancelled)?;
        // Ancestor signatures and the empty state must be available before
        // checking override and state contracts. A cycle is diagnosed by the
        // shared ancestry validator even when no members exist.
        let mut ordered = self.parts.clone();
        ordered.sort_by_cached_key(|part| super::super::world::lineage(world, part.name()).count());
        for &part in &ordered {
            let script = &mut analysis
                .units
                .get_mut(&part.owner)
                .expect("source unit")
                .script;
            for member in &part.fragment.members {
                checkpoint(cancelled)?;
                let mut collect = Collector {
                    part,
                    world,
                    script,
                    jobs: &mut self.jobs,
                    facts: &mut facts,
                };
                collect.member(member, None);
            }
        }
        for &part in &ordered {
            if part.fragment.kind == ast::FragmentKind::Module {
                // The state itself has already been rejected. None of its
                // nested declarations can introduce module-level contracts.
                continue;
            }
            let script = &mut analysis
                .units
                .get_mut(&part.owner)
                .expect("source unit")
                .script;
            for state in &part.fragment.members {
                let ast::MemberKind::State(members) = &state.kind else {
                    continue;
                };
                for member in members {
                    checkpoint(cancelled)?;
                    Collector {
                        part,
                        world,
                        script,
                        jobs: &mut self.jobs,
                        facts: &mut facts,
                    }
                    .member(member, Some(&state.name.text));
                }
            }
        }
        self.forms(world, &mut facts, cancelled)?;
        for &part in self.parts.iter().filter(|part| part.embedded) {
            check_imports(world, part, &mut facts);
        }
        self.bind_library(view, analysis, world, &mut facts, cancelled)?;
        for &part in self.parts.iter().filter(|part| !part.embedded) {
            check_imports(world, part, &mut facts);
        }
        exports::project(world);
        exports::check_abi(world, &mut facts);
        world.reed.facts = facts;
        Ok(())
    }
}

pub(super) fn modifiers(
    part: Part<'_>,
    mods: &ast::Modifiers,
    allowed: &[&str],
    annotations: &[&str],
    facts: &mut Facts,
) {
    let mut seen = HashSet::new();
    let mut visibility = false;
    for item in &mods.keywords {
        let access = matches!(item.text.as_str(), "pub" | "private" | "export");
        if !allowed.contains(&item.text.as_str())
            || !seen.insert(&item.text)
            || (access && visibility)
        {
            facts.error(
                part.at(item),
                "reed.modifier",
                format!("invalid or repeated modifier {}", item.text),
            );
        }
        visibility |= access;
    }
    for item in &mods.annotations {
        if !annotations.contains(&item.text.as_str()) || !seen.insert(&item.text) {
            facts.error(
                part.at(item),
                "reed.annotation",
                format!("invalid or repeated annotation @{}", item.text),
            );
        }
    }
}

fn imports(world: &World, part: Part<'_>, facts: &mut Facts) -> super::Imports {
    let mut result = super::Imports::default();
    let mut previous_owner = None;
    for import in &part.fragment.imports {
        let Some(first) = import.path.first() else {
            continue;
        };
        let owner = &first.text;
        // Grouped imports share a single qualifier token.
        if !matches!(previous_owner, Some((at, _)) if at == first.range) {
            let binding = world.owner(owner);
            previous_owner = Some((first.range, binding.is_some()));
            if let Some(super::Owner { symbol, definition }) = binding {
                facts.record(
                    part.at(first),
                    symbol,
                    Type::Script(owner.clone()),
                    definition,
                    false,
                );
            } else if let Some(message) = world.disabled_module(owner) {
                facts.error(part.at(first), "reed.skse-disabled", message);
            } else {
                facts.error(
                    part.at(first),
                    "reed.unknown-import",
                    format!("unknown script or module {owner}"),
                );
            }
        }
        if matches!(previous_owner, Some((_, false))) {
            continue;
        }
        if import.extension {
            let [_, member] = &import.path[..] else {
                facts.error(
                    span(part.file, import.range),
                    "reed.import-path",
                    "an extension import must name a function",
                );
                continue;
            };
            let alias = import.alias.as_ref().unwrap_or(member);
            let candidates = result.extensions.entry(alias.text.clone()).or_default();
            let candidate = (owner.clone(), member.text.clone());
            if candidates.contains(&candidate) {
                facts.error(
                    part.at(alias),
                    "reed.duplicate-import",
                    format!(
                        "extension {}.{} is already imported as {}",
                        owner, member.text, alias.text
                    ),
                );
            } else {
                candidates.push(candidate);
            }
            continue;
        }
        let (entry, last) = match &import.path[..] {
            [item] => (Import::Owner(owner.clone()), item),
            [_, item] => (Import::Member(owner.clone(), item.text.clone()), item),
            _ => {
                facts.error(
                    span(part.file, import.range),
                    "reed.import-path",
                    "import a script, module, global function or constant",
                );
                continue;
            },
        };
        let alias = import.alias.as_ref().unwrap_or(last);
        if result.ordinary.insert(alias.text.clone(), entry).is_some() {
            facts.error(
                part.at(alias),
                "reed.duplicate-import",
                format!("{} is already imported in this declaration", alias.text),
            );
        }
    }
    result
}

fn check_imports(world: &World, part: Part<'_>, facts: &mut Facts) {
    for import in &part.fragment.imports {
        let [owner, member] = &import.path[..] else {
            if let (Some(alias), [owner]) = (&import.alias, &import.path[..])
                && let Some(super::Owner { symbol, definition }) = world.owner(&owner.text)
            {
                facts.record(
                    part.at(alias),
                    symbol,
                    Type::Script(owner.text.clone()),
                    definition,
                    false,
                );
            }
            continue;
        };
        let Some(entry) = world.entry(&owner.text, &member.text, true) else {
            if world.owner(&owner.text).is_none() {
                continue;
            }
            if let Some(message) = world.unavailable_helper(&owner.text, &member.text) {
                facts.error(part.at(member), "reed.library-api", message);
                continue;
            }
            facts.error(
                part.at(member),
                "reed.unknown-import",
                format!("no importable member {}.{}", owner.text, member.text),
            );
            continue;
        };
        if import.extension && entry.extension_receiver().is_none() {
            facts.conflict(
                part.at(member),
                "reed.invalid-extension",
                "an extension requires a global function with a receiver parameter",
                entry.info.definition,
            );
        } else if !entry.visible(part.name()) || (!entry.info.global && entry.constant.is_none()) {
            facts.conflict(
                part.at(member),
                "reed.inaccessible-import",
                "only accessible global functions, constants, enums, forms and module events can be imported",
                entry.info.definition,
            );
        }
        facts.reference(part.at(member), &entry);
        if let Some(alias) = &import.alias {
            facts.reference(part.at(alias), &entry);
        }
    }
}

fn runtime_symbol(
    part: Part<'_>,
    member: &ast::Member,
    namespace: MemberNamespace,
    access: Access,
    state: Option<&str>,
    inherited: Option<&Entry>,
) -> Symbol {
    let owner = part.name();
    let name = &member.name.text;
    let runtime = if let Some(parent) = inherited {
        parent.runtime().to_owned()
    } else if access == Access::Export
        || member.modifiers.annotated("editor")
        || (namespace == MemberNamespace::Variable && member.modifiers.annotated("unmangled"))
    {
        name.clone()
    } else {
        internal(owner, name)
    };
    if let Some(state) = state {
        Symbol::StateMember {
            script: owner.into(),
            state: state.into(),
            name: runtime,
        }
    } else {
        Symbol::Member {
            script: owner.into(),
            name: runtime,
            namespace,
        }
    }
}

pub(super) fn insert(
    world: &mut World,
    part: Part<'_>,
    state: Option<&str>,
    entry: Entry,
    facts: &mut Facts,
) -> bool {
    let unit = world
        .reed
        .units
        .get_mut(part.name())
        .expect("collected header");
    let info = &entry.info;
    let at = info.definition.expect("Reed definition");
    let name = &info.name;
    if key(name).starts_with("__reed_") {
        facts.error(
            at,
            "reed.reserved-name",
            "the __reed_ prefix is reserved for generated names",
        );
    }
    if let Some(previous) = unit.declaration(state, name) {
        if let Some(retained) = previous.info.definition {
            world.signature_owners.insert(at, retained);
        }
        facts.conflict(
            at,
            "reed.duplicate-member",
            format!("duplicate declaration of {name}"),
            previous.info.definition,
        );
        return false;
    }
    if let Some(runtime) = entry.runtime_name() {
        if runtime == name
            && let Some(previous) = unit.runtime_entry(state, runtime)
        {
            if let Some(retained) = previous.info.definition {
                world.signature_owners.insert(at, retained);
            }
            facts.conflict(
                at,
                "reed.abi-collision",
                format!(
                    "{name} conflicts with {} in the case-insensitive Papyrus interface",
                    previous.info.name
                ),
                previous.info.definition,
            );
            return false;
        }
        if runtime == name || entry.callable() {
            unit.runtime.insert(
                (state.unwrap_or_default().to_owned(), key(runtime)),
                name.clone(),
            );
        }
    }
    let names = &mut unit.names;
    if let Some(state) = state {
        names.states.insert((state.into(), name.clone()), entry);
    } else {
        names.members.insert(name.clone(), entry);
    }
    true
}

struct Collector<'a, 'b> {
    part: Part<'a>,
    world: &'b mut World,
    script: &'b mut Script,
    jobs: &'b mut Vec<Job<'a>>,
    facts: &'b mut Facts,
}

impl<'a> Collector<'a, '_> {
    fn member(&mut self, member: &'a ast::Member, state: Option<&str>) {
        let start = self.facts.diagnostics.len();
        match &member.kind {
            ast::MemberKind::Function(f) | ast::MemberKind::Event(f) => {
                self.function(member, f, state);
            },
            _ if state.is_some() => return,
            ast::MemberKind::Property(property) => self.property(member, property),
            ast::MemberKind::Binding(binding) if binding.kind != ast::BindingKind::Const => {
                self.field(member, binding);
            },
            ast::MemberKind::State(_) => self.state(member),
            ast::MemberKind::Binding(_)
            | ast::MemberKind::Enum { .. }
            | ast::MemberKind::Form { .. } => {},
        }
        if start == self.facts.diagnostics.len() {
            return;
        }
        let name = self.part.at(&member.name);
        let owners = &mut self.world.signature_owners;
        let retained = owners.get(&name).copied().unwrap_or(name);
        for error in &self.facts.diagnostics[start..] {
            if let Some(at) = error.primary
                && at != retained
            {
                owners.insert(at, retained);
            }
        }
    }

    fn ty(&mut self, node: &ast::TypeRef) -> Type {
        if self.part.embedded
            && let Some(ty) = super::specialize::placeholder(self.part.name(), node)
        {
            return ty;
        }
        check_type(
            self.world,
            self.part.scope(self.world),
            self.part.file,
            node,
            self.facts,
        )
    }

    /// The VM has no enum tag. Keep unchecked external integers out of the
    /// closed domain used to prove match exhaustiveness.
    fn check_external_type(&mut self, node: &ast::TypeRef, ty: &Type) {
        let ty = super::base(ty);
        let element = if let Type::Array(inner) = ty {
            inner.as_ref()
        } else {
            ty
        };
        if matches!(element, Type::Enum { .. }) {
            self.facts.error(
                span(self.part.file, node.range),
                "reed.enum-abi",
                "use Int for enum or flags values at a Papyrus interface",
            );
        }
    }

    /// A Papyrus caller may supply None even when all Reed callers pass a value.
    fn exported_input(&mut self, node: &ast::TypeRef, ty: &Type) {
        self.check_external_type(node, ty);
        if matches!(ty, Type::Script(_) | Type::Array(_)) {
            self.facts.error(
                span(self.part.file, node.range),
                "reed.nullable-input",
                "Papyrus can supply None here. Mark the reference or array type with ?",
            );
        }
    }

    fn module(&self) -> bool { self.part.fragment.kind == ast::FragmentKind::Module }

    fn add(
        &mut self,
        fact: MemberFact,
        implementation: Option<Implementation<'a>>,
        infer: bool,
    ) -> MemberId {
        let id = MemberId(self.script.members.len());
        if !matches!(fact.symbol, Symbol::PropertyAccessor { .. }) {
            self.facts
                .declare(fact.span, fact.symbol.clone(), fact.ty.clone());
            self.script.declarations.push(folio_hir::DeclarationFact {
                symbol: fact.symbol.clone(),
                ty: fact.ty.clone(),
                span: fact.span,
            });
        }
        self.script.members_mut().push(fact);
        if let Some(syntax) = implementation {
            self.jobs.push(Job {
                part: self.part,
                id,
                syntax,
                infer,
            });
        }
        id
    }

    fn state(&mut self, member: &ast::Member) {
        let at = self.part.at(&member.name);
        modifiers(self.part, &member.modifiers, &["auto"], &[], self.facts);
        if self.module() {
            self.facts
                .error(at, "reed.module-member", "a module cannot declare states");
            return;
        }
        let owner = self.part.name();
        let name = &member.name.text;
        let script = self
            .world
            .scripts
            .sources
            .get_mut(&key(owner))
            .expect("collected header");
        let definition = std::sync::Arc::make_mut(script)
            .state_names
            .entry(name.clone())
            .or_insert(Some(at))
            .expect("a Reed state has a source declaration");
        self.facts.record(
            at,
            Symbol::State {
                script: owner.into(),
                name: name.clone(),
            },
            Type::Void,
            Some(definition),
            at == definition,
        );
        let auto = member.modifiers.has("auto");
        if let Some(previous) = self
            .script
            .states
            .iter_mut()
            .find(|s| s.name.eq_ignore_ascii_case(&member.name.text))
        {
            if previous.name != member.name.text {
                self.facts.conflict(
                    at,
                    "reed.abi-collision",
                    "state names collide on Skyrim",
                    Some(previous.span),
                );
            }
            previous.auto |= auto;
        } else {
            self.script.states.push(StateFact {
                name: member.name.text.clone(),
                span: at,
                auto,
            });
        }
        if auto && self.script.states.iter().filter(|s| s.auto).count() > 1 {
            self.facts.error(
                at,
                "reed.multiple-auto-states",
                "a script has only one initial state",
            );
        }
    }
}

fn implementation(body: &ast::Body) -> Option<Implementation<'_>> {
    match body {
        ast::Body::Block(block) => Some(Implementation::Block(block)),
        ast::Body::Expr(expr) => Some(Implementation::Expression(expr)),
        ast::Body::Declaration | ast::Body::EventName(_) => None,
    }
}

fn prepare_part(world: &mut World, part: Part<'_>, facts: &mut Facts) {
    let annotations: &[&str] = if part.fragment.kind == ast::FragmentKind::Script {
        &["hidden", "conditional"]
    } else {
        &[]
    };
    modifiers(part, &part.fragment.modifiers, &[], annotations, facts);
    let name = part.name();
    if part.fragment.kind == ast::FragmentKind::Module && world.exact_script(name).is_some() {
        facts.error(
            part.at(&part.fragment.name),
            "reed.duplicate-owner",
            format!("module {name} conflicts with a selected script"),
        );
    }
    if key(name).starts_with("__reed_") || matches!(name, "Int" | "Float" | "String" | "Bool") {
        facts.error(
            part.at(&part.fragment.name),
            "reed.reserved-name",
            format!("{name} is reserved"),
        );
    }
    if let Some(parent) = &part.fragment.parent {
        if let Some(info) = world.exact_script(&parent.text) {
            facts.record(
                part.at(parent),
                Symbol::Script(info.name.clone()),
                Type::Script(info.name.clone()),
                info.definition,
                false,
            );
        } else if world.scripts.contains_key(&key(&parent.text)) {
            facts.error(
                part.at(parent),
                "reed.parent-case",
                "parent script names are case-sensitive",
            );
        }
    }
    let names = &mut world
        .reed
        .units
        .get_mut(name)
        .expect("collected header")
        .names;
    for member in &part.fragment.members {
        if !matches!(member.kind, ast::MemberKind::State(_)) {
            let access = Access::declared(&member.modifiers);
            let callable = match member.kind {
                ast::MemberKind::Function(_) => true,
                ast::MemberKind::Event(_) => part.fragment.kind != ast::FragmentKind::Module,
                _ => false,
            };
            names.declared.insert(
                member.name.text.clone(),
                super::ReservedMember { access, callable },
            );
        }
    }
    part.scope_mut(world).imports = imports(world, part, facts);
}
