//! Completion uses the source namespace before member names are encoded for Skyrim.
use std::collections::BTreeMap;

use folio_hir::{MemberNamespace, ReceiverKind};

use super::{
    super::{
        cancellation::Cancellation,
        editor::{Usage, prefix_entries},
        world::lineage,
    },
    AnalysisCancelled, AnalysisView, Entry, ExpressionFact, FileId, Import, MemberKind, Scope,
    Symbol, Type, World, ast, base, checkpoint, key, nullable,
};
use crate::CompletionCandidate;

mod events;

impl AnalysisView {
    /// Project a library declaration onto the checked first argument or a
    /// completion receiver, retaining the physical parameter names and spans.
    pub fn reed_specialized_member(
        &self,
        at: folio_source::SourceSpan,
        first: &Type,
    ) -> Option<folio_hir::MemberFact> {
        let family = self.semantic().world.template(Some(at))?;
        let mut member = self.member(self.definition_id(at)?)?.clone();
        let (parameter, result) = family.signature(first, &member.ty)?;
        member.ty = result;
        for param in &mut member.parameters {
            param.ty.clone_from(&parameter);
        }
        Some(member)
    }
}

pub(in super::super) fn completion_candidates(
    view: &AnalysisView,
    file: FileId,
    byte: usize,
    receiver: Option<&ExpressionFact>,
    prefix: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<CompletionCandidate>, AnalysisCancelled> {
    let world = &view.semantic().world;
    let Some(text) = view.text(file).filter(|text| text.is_char_boundary(byte)) else {
        return Ok(Vec::new());
    };
    let Some(parse) = view.reed_parse(file) else {
        return Ok(Vec::new());
    };
    let end = parse.fragments.partition_point(|f| f.range.start <= byte);
    let Some(fragment) = parse.fragments[..end]
        .last()
        .filter(|f| byte <= f.range.end)
    else {
        return Ok(Vec::new());
    };
    let Some(scope) = world.reed.scopes.get(&super::span(file, fragment.range)) else {
        return Ok(Vec::new());
    };
    let position = fragment.members.partition_point(|m| m.range.end < byte);
    let member = fragment
        .members
        .get(position)
        .filter(|m| m.range.start <= byte);
    let global = fragment.kind == ast::FragmentKind::Module
        || member.is_some_and(|m| m.modifiers.has("global"));
    let root = parse.syntax();
    let usage = Usage::at(
        &root,
        byte,
        ast::SyntaxKind::Ident,
        ast::SyntaxKind::AssignStmt,
        ast::SyntaxKind::is_trivia,
    );
    let mut collector = Collector {
        world,
        scope,
        prefix,
        usage,
        extension_import: false,
        callbacks_only: false,
        array_pattern: parse.array_pattern_at(byte).is_some(),
        registration: None,
        names: BTreeMap::new(),
        cancel: Cancellation::new(cancelled),
    };
    let source = text[..byte].strip_suffix(prefix).unwrap_or(&text[..byte]);
    let before = source.trim_end();
    let qualifier = before
        .strip_suffix("?.")
        .or_else(|| before.strip_suffix('.').filter(|s| !s.ends_with('.')))
        .filter(|_| parse.shorthand_dot(source.len()).is_none());
    if let Some(owner) = parse.import_owner(source.len()) {
        // Import paths select the declared owner, even when an instance field
        // or a local alias shadows its name in ordinary expressions.
        if world.owner(owner.text()).is_some() {
            collector.extension_import = owner.parent().is_some_and(|node| {
                node.children()
                    .any(|child| child.kind() == ast::SyntaxKind::ExtensionModifier)
            });
            collector.members(owner.text(), None, Some(ReceiverKind::Script), true)?;
        }
    } else if let Some((operator, script)) = parse.name_argument(source.len()) {
        match operator {
            ast::NameOperator::Callback => {
                collector.callbacks_only = true;
                collector.registration = world.reed.facts.registration(file, byte);
                if let Some(owner) =
                    world.runtime_owner(scope, script.as_ref().map(ast::SyntaxToken::text))
                {
                    collector.members(&owner.name, None, None, false)?;
                }
            },
            ast::NameOperator::State => {
                collector.states(script.as_ref().map(ast::SyntaxToken::text))?;
            },
        }
    } else if let Some(fact) = receiver {
        collector.qualified(&fact.ty, fact.receiver_kind())?;
    } else if let Some(source) = qualifier {
        // A trailing dot need not have a completed access expression yet.
        if let Some((ty, kind)) =
            collector.incomplete_receiver(text, source.trim_end(), file, byte, global)?
        {
            collector.qualified(&ty, kind)?;
        }
    } else {
        let state = member
            .filter(|m| matches!(m.kind, ast::MemberKind::State(_)))
            .map(|m| m.name.text.as_str());
        collector.members(&scope.owner, state, None, global)?;
        if !global {
            collector.intrinsics(&Type::Script(scope.owner.clone()));
        }
        if collector.usage == Usage::Read {
            collector.imports_and_owners()?;
        }
        // Locals take precedence even when an immutable binding hides a writable field.
        collector.locals(text, byte)?;
    }
    checkpoint(cancelled)?;
    Ok(collector.names.into_values().flatten().collect())
}

fn ident_char(c: char) -> bool { c.is_ascii_alphanumeric() || c == '_' }

impl Scope {
    /// Select one body by its start before checking individual lexical extents.
    fn locals_at(&self, byte: usize) -> &[super::ScopedLocal] {
        self.locals
            .range(..=byte)
            .next_back()
            .map_or(&[], |(_, bindings)| bindings.as_ref())
    }
}

struct Collector<'a> {
    world: &'a World,
    scope: &'a Scope,
    prefix: &'a str,
    usage: Usage,
    extension_import: bool,
    callbacks_only: bool,
    array_pattern: bool,
    registration: Option<&'a super::Registration>,
    names: BTreeMap<String, Vec<CompletionCandidate>>,
    cancel: Cancellation<'a>,
}

impl Collector<'_> {
    fn states(&mut self, qualifier: Option<&str>) -> Result<(), AnalysisCancelled> {
        let Some(owner) = self.world.runtime_owner(self.scope, qualifier) else {
            return Ok(());
        };
        for script in lineage(self.world, &owner.name) {
            for (name, definition) in prefix_entries(&script.state_names, self.prefix) {
                self.cancel.check()?;
                self.names.entry(name.clone()).or_insert_with(|| {
                    vec![CompletionCandidate {
                        spelling: Some(name.clone()),
                        extension: None,
                        symbol: Symbol::State {
                            script: script.name.clone(),
                            name: name.clone(),
                        },
                        ty: Type::Void,
                        definition: *definition,
                    }]
                });
            }
        }
        Ok(())
    }

    fn incomplete_receiver(
        &mut self,
        text: &str,
        source: &str,
        file: FileId,
        byte: usize,
        global: bool,
    ) -> Result<Option<(Type, ReceiverKind)>, AnalysisCancelled> {
        let start = source.trim_end_matches(ident_char).len();
        let name = &source[start..];
        if name.is_empty() || (global && matches!(name, "self" | "parent")) {
            return Ok(None);
        }
        let owner = &self.scope.owner;
        if name == "self" {
            return Ok(Some((Type::Script(owner.clone()), ReceiverKind::SelfRef)));
        }
        if name == "parent" {
            return Ok(self
                .world
                .exact_script(owner)
                .and_then(|s| s.parent.clone())
                .map(|parent| (Type::Script(parent), ReceiverKind::Parent)));
        }
        if let Some(facts) = self.world.reed.facts.occurrences.get(&file) {
            let index = facts.partition_point(|fact| fact.span.range.start < start);
            if let Some(fact) = facts[index..]
                .iter()
                .take_while(|fact| fact.span.range.start == start)
                .find(|fact| fact.span.range.end == source.len())
            {
                let kind = match fact.symbol {
                    Symbol::Script(_) | Symbol::Enum { .. } => ReceiverKind::Script,
                    Symbol::SelfReceiver { .. } => ReceiverKind::SelfRef,
                    Symbol::ParentReceiver { .. } => ReceiverKind::Parent,
                    _ => ReceiverKind::Instance,
                };
                return Ok(Some((fact.ty.clone(), kind)));
            }
        }
        // Recovery may drop the receiver itself. Consult only bindings that are
        // valid in this fragment, never the locals or imports of a sibling impl.
        for binding in self.scope.locals_at(byte).iter().rev() {
            self.cancel.check()?;
            let local = &binding.declaration;
            let range = local.span.range;
            if binding.visible_at(byte) && text.get(range.start..range.end) == Some(name) {
                return Ok(Some((local.ty.clone(), ReceiverKind::Instance)));
            }
        }
        if let Some(entry) = self.world.value(self.scope, None, name)
            && entry.visible(owner)
            && entry.readable(owner)
            && (!global || entry.info.global || entry.constant.is_some())
        {
            let kind = if matches!(entry.symbol, Symbol::Enum { .. }) {
                ReceiverKind::Script
            } else {
                ReceiverKind::Instance
            };
            return Ok(Some((entry.info.ty, kind)));
        }
        let resolved = match self.scope.imports.ordinary.get(name) {
            Some(Import::Owner(alias)) => alias,
            _ => name,
        };
        Ok(self
            .world
            .owner(resolved)
            .map(|_| (Type::Script(resolved.into()), ReceiverKind::Script)))
    }

    fn qualified(&mut self, ty: &Type, kind: ReceiverKind) -> Result<(), AnalysisCancelled> {
        let ty = base(ty);
        // Only a type qualifier selects variants. A local of this enum type is a value.
        if kind == ReceiverKind::Script
            && let Some(variants) = self.world.variants(ty)
        {
            for (name, variant) in prefix_entries(variants, self.prefix) {
                self.cancel.check()?;
                self.member(name, variant, Some(kind), true);
            }
        }
        if let Type::Script(name) = ty {
            self.members(name, None, Some(kind), kind == ReceiverKind::Script)?;
        }
        if !matches!(kind, ReceiverKind::Script | ReceiverKind::Parent) {
            self.intrinsics(ty);
            self.extensions(ty)?;
        }
        Ok(())
    }

    fn extensions(&mut self, ty: &Type) -> Result<(), AnalysisCancelled> {
        if self.usage != Usage::Read || self.array_pattern || matches!(ty, Type::None | Type::Error)
        {
            return Ok(());
        }
        for (alias, _) in prefix_entries(&self.scope.imports.extensions, self.prefix) {
            self.cancel.check()?;
            let mut matching = self.world.extensions(self.scope, alias, ty);
            let Some(entry) = matching.next() else {
                continue;
            };
            // A property can coexist with a callable extension. Even an
            // inaccessible instance method claims the call first.
            if matching.next().is_some()
                || matches!(ty, Type::Script(owner) if self.world.entry(owner, alias, true)
                    .is_some_and(|member| member.callable() && !member.info.global))
                || crate::intrinsic_signature(alias, Some((ty, crate::SourceLanguage::Reed)))
                    .is_some_and(|sig| sig.callable && sig.name == *alias)
            {
                continue;
            }
            let mut candidate = self.candidate(alias, &entry, None);
            candidate.extension = Some(format!("{}.{}", entry.owner(), entry.info.name));
            self.names.entry(alias.into()).or_default().push(candidate);
        }
        Ok(())
    }

    fn intrinsics(&mut self, receiver: &Type) {
        if self.usage != Usage::Read || self.array_pattern {
            return;
        }
        for mut candidate in crate::intrinsics::intrinsic_candidates(
            receiver,
            crate::SourceLanguage::Reed,
            self.prefix,
        ) {
            if let Symbol::Intrinsic { name } = &candidate.symbol
                && name.starts_with(self.prefix)
            {
                candidate.spelling = Some(name.clone());
                self.names
                    .entry(name.clone())
                    .or_insert_with(|| vec![candidate]);
            }
        }
    }

    fn locals(&mut self, text: &str, byte: usize) -> Result<(), AnalysisCancelled> {
        for binding in self.scope.locals_at(byte) {
            self.cancel.check()?;
            if !binding.visible_at(byte) {
                continue;
            }
            let local = &binding.declaration;
            let range = local.span.range;
            let Some(name) = text
                .get(range.start..range.end)
                .filter(|n| n.starts_with(self.prefix))
            else {
                continue;
            };
            if !self.usage.permits(true, binding.mutable) {
                self.names.remove(name);
                continue;
            }
            self.names.insert(
                name.into(),
                vec![CompletionCandidate {
                    spelling: Some(name.into()),
                    extension: None,
                    symbol: local.symbol.clone(),
                    ty: local.ty.clone(),
                    definition: local.definition,
                }],
            );
        }
        Ok(())
    }

    /// A Reed declaration shadows the entire name. A Papyrus declaration
    /// shadows only its own namespace, including across inheritance.
    fn shadows(&self, name: &str, entry: &Entry) -> bool {
        self.names.get(name).is_some_and(|items| {
            items.iter().any(|item| match &item.symbol {
                Symbol::Member {
                    script, namespace, ..
                } if !self.world.reed.units.contains_key(script) => {
                    *namespace == entry.info.kind.namespace()
                        || !matches!(
                            namespace,
                            MemberNamespace::Property | MemberNamespace::Callable
                        )
                },
                _ => true,
            })
        })
    }

    fn member(&mut self, name: &str, entry: &Entry, receiver: Option<ReceiverKind>, global: bool) {
        let is_global = entry.info.global || entry.constant.is_some();
        if !name.starts_with(self.prefix)
            || self.shadows(name, entry)
            || (self.extension_import && entry.extension_receiver().is_none())
            || (self.array_pattern
                && !matches!(entry.symbol, Symbol::Enum { .. })
                && (entry.constant.is_none() || matches!(entry.symbol, Symbol::ModEvent { .. })))
            || (!self.world.reed.skse && matches!(entry.symbol, Symbol::ModEvent { .. }))
            || (self.callbacks_only && !entry.external_callback())
            || self
                .registration
                .is_some_and(|site| !site.matches(self.world, entry.owner(), name))
            || (global && !is_global)
            || (receiver.is_some() && global != is_global)
            || (receiver == Some(ReceiverKind::Parent) && !entry.callable())
            || (entry.info.kind == MemberKind::Variable
                && !is_global
                && !matches!(receiver, None | Some(ReceiverKind::SelfRef)))
            || !entry.visible(&self.scope.owner)
            || !self.usage.permits(
                entry.callable() || entry.readable(&self.scope.owner),
                !entry.callable() && entry.writable(&self.scope.owner),
            )
        {
            return;
        }
        let candidate = self.candidate(name, entry, receiver);
        self.names.entry(name.into()).or_default().push(candidate);
    }

    fn candidate(
        &self,
        name: &str,
        entry: &Entry,
        receiver: Option<ReceiverKind>,
    ) -> CompletionCandidate {
        let mut ty = self
            .world
            .reed
            .inferred(&entry.symbol, entry.info.definition)
            .unwrap_or(&entry.info.ty)
            .clone();
        if entry.foreign_result(receiver) {
            ty = nullable(ty);
        }
        CompletionCandidate {
            spelling: Some(name.into()),
            extension: None,
            symbol: entry.symbol.clone(),
            ty,
            definition: entry.info.definition,
        }
    }

    fn members(
        &mut self,
        owner: &str,
        state: Option<&str>,
        receiver: Option<ReceiverKind>,
        global: bool,
    ) -> Result<(), AnalysisCancelled> {
        if let Some(module) = self.world.reed.units.get(owner).filter(|unit| unit.module) {
            for (name, entry) in prefix_entries(&module.names.members, self.prefix) {
                self.cancel.check()?;
                self.member(name, entry, receiver, global);
            }
            return Ok(());
        }
        let folded = key(self.prefix);
        for script in lineage(self.world, owner) {
            self.cancel.check()?;
            if let Some(unit) = self.world.reed.units.get(&script.name) {
                if let Some(state) = state {
                    for ((s, name), entry) in &unit.names.states {
                        self.cancel.check()?;
                        if s == state {
                            self.member(name, entry, receiver, global);
                        }
                    }
                }
                for (name, entry) in prefix_entries(&unit.names.members, self.prefix) {
                    self.cancel.check()?;
                    self.member(name, entry, receiver, global);
                }
            } else {
                for table in [&script.members.callables, &script.members.properties] {
                    for (_, info) in prefix_entries(table, &folded) {
                        self.cancel.check()?;
                        if info.name.starts_with(self.prefix) {
                            self.member(
                                &info.name,
                                &Entry::papyrus(script, info),
                                receiver,
                                global,
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn imports_and_owners(&mut self) -> Result<(), AnalysisCancelled> {
        for (alias, import) in prefix_entries(&self.scope.imports.ordinary, self.prefix) {
            self.cancel.check()?;
            match import {
                Import::Owner(name) => self.owner(alias, name),
                Import::Member(owner, name) => {
                    if let Some(entry) = self.world.entry(owner, name, true) {
                        self.member(alias, &entry, None, true);
                    }
                },
            }
        }
        for (_, script) in self.world.scripts.matching(&key(self.prefix)) {
            self.cancel.check()?;
            if script.name.starts_with(self.prefix) {
                self.owner(&script.name, &script.name);
            }
        }
        for (name, unit) in prefix_entries(&self.world.reed.units, self.prefix) {
            self.cancel.check()?;
            if unit.module {
                self.owner(name, name);
            }
        }
        Ok(())
    }

    fn owner(&mut self, spelling: &str, name: &str) {
        if let Some(owner) = self.world.owner(name) {
            self.names.entry(spelling.into()).or_insert_with(|| {
                vec![CompletionCandidate {
                    spelling: Some(spelling.into()),
                    extension: None,
                    symbol: owner.symbol,
                    ty: Type::Script(name.into()),
                    definition: owner.definition,
                }]
            });
        }
    }
}

#[cfg(test)]
mod tests;
