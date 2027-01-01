//! Prefix selection uses indexed checker names before candidate materialization.
use folio_hir::{ExpressionFact, MemberNamespace, ReceiverKind};

use super::{
    AnalysisCancelled, AnalysisView, AnalyzedUnit, BTreeMap, BTreeSet, Declaration, FileId,
    HirMemberKind, MemberFact, MemberInfo, ScriptInfo, Symbol, SyntaxKind, SyntaxNode, Type, World,
    cancellation::{Cancellation, checkpoint},
    enclosing_name, key, lookup_callable_member, lookup_member, lookup_state_member, span,
};

pub(crate) fn completion_candidates(
    view: &AnalysisView,
    file: FileId,
    byte: usize,
    receiver: Option<&ExpressionFact>,
    prefix: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<crate::CompletionCandidate>, AnalysisCancelled> {
    view.try_warm_semantics(cancelled)?;
    checkpoint(cancelled)?;
    let analysis = view.semantic();
    if view.language(file) == Some(crate::SourceLanguage::Reed) {
        return super::reed::editor::completion_candidates(
            view, file, byte, receiver, prefix, cancelled,
        );
    }
    let Some(facts) = analysis.single(file) else {
        return Ok(Vec::new());
    };
    let Some(name) = &facts.script.name else {
        return Ok(Vec::new());
    };
    let world = &analysis.world;
    let Some(current) = world.scripts.get(&key(&name.text)) else {
        return Ok(Vec::new());
    };
    let Some(parse) = view.parse(file) else {
        return Ok(Vec::new());
    };
    let root = parse.syntax();
    let usage = Usage::at(
        &root,
        byte,
        SyntaxKind::Ident,
        SyntaxKind::AssignmentStmt,
        SyntaxKind::is_trivia,
    );
    let callable = byte
        .try_into()
        .ok()
        .filter(|offset| *offset <= root.text_range().end())
        .and_then(|offset| {
            let tokens = root.token_at_offset(offset);
            // Check both sides to retain inclusive callable boundaries at the cursor.
            [tokens.clone().left_biased(), tokens.right_biased()]
                .into_iter()
                .flatten()
                .filter_map(|token| token.parent())
                .flat_map(|parent| parent.ancestors())
                .find(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::FunctionDecl | SyntaxKind::EventDecl
                    )
                })
        });
    let owner = callable.as_ref().and_then(|node| {
        facts.script.members.iter().find(|member| {
            let at = span(file, node);
            at.range.start <= member.span.range.start && member.span.range.end <= at.range.end
        })
    });
    let context_global = owner
        .is_some_and(|member| matches!(member.kind, HirMemberKind::Function { global: true, .. }));
    let mut collector = CandidateCollector::new(world, prefix, cancelled);
    let kind = receiver.map(ExpressionFact::receiver_kind);
    let globals_only = kind == Some(ReceiverKind::Script) || (kind.is_none() && context_global);
    let receiver = receiver.map(|fact| &fact.ty);
    if let Some(receiver @ Type::Array(_)) = receiver {
        if usage != Usage::Read {
            return Ok(Vec::new());
        }
        for candidate in
            crate::intrinsics::intrinsic_candidates(receiver, facts.script.language, prefix)
        {
            collector
                .names
                .insert(key(symbol_name(&candidate.symbol)), vec![candidate]);
        }
        checkpoint(cancelled)?;
        return Ok(collector.names.into_values().flatten().collect());
    }
    if receiver.is_none() {
        collector.collect_locals(file, facts, &root, owner, byte)?;
    }
    let receiver_name = match receiver {
        Some(Type::Script(name)) => name.as_str(),
        None => &current.name,
        _ => return Ok(Vec::new()),
    };
    let state = callable
        .as_ref()
        .and_then(|node| enclosing_name(node, SyntaxKind::StateDecl, "state"));
    collector.collect_members(receiver_name, state.as_deref(), kind, globals_only, usage)?;
    if receiver.is_none() && usage == Usage::Read {
        let imports = view
            .located_declarations(file)
            .expect("semantic source files retain declaration inputs");
        collector.collect_globals(&imports)?;
    }
    if !globals_only && usage == Usage::Read {
        collector.collect_state_methods(receiver_name, facts.script.language);
    }
    checkpoint(cancelled)?;
    Ok(collector.names.into_values().flatten().collect())
}

/// Only an assignment operator belonging to an assignment statement makes
/// the preceding name a write. This excludes named arguments and defaults.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Usage {
    Read,
    Write,
    Compound,
}

impl Usage {
    pub(super) fn at<L: rowan::Language>(
        root: &rowan::SyntaxNode<L>,
        byte: usize,
        ident: L::Kind,
        assignment: L::Kind,
        trivia: fn(L::Kind) -> bool,
    ) -> Self {
        let mut next = byte
            .try_into()
            .ok()
            .filter(|offset| *offset <= root.text_range().end())
            .and_then(|offset| root.token_at_offset(offset).right_biased());
        if let Some(token) = &next
            && token.kind() == ident
        {
            next = token.next_token();
        }
        while let Some(token) = next {
            if trivia(token.kind()) {
                next = token.next_token();
                continue;
            }
            if token.parent().is_some_and(|node| node.kind() == assignment) {
                return match token.text() {
                    "=" => Self::Write,
                    "+=" | "-=" | "*=" | "/=" | "%=" | "|=" | "&=" | "??=" => Self::Compound,
                    _ => Self::Read,
                };
            }
            break;
        }
        Self::Read
    }

    pub(super) fn permits(self, readable: bool, writable: bool) -> bool {
        match self {
            Self::Read => readable,
            Self::Write => writable,
            Self::Compound => readable && writable,
        }
    }
}

/// Candidate identity and cancellation are shared across completion lookup priorities.
struct CandidateCollector<'a> {
    world: &'a World,
    indexed_prefix: String,
    names: BTreeMap<String, Vec<crate::CompletionCandidate>>,
    cancellation: Cancellation<'a>,
}

impl<'a> CandidateCollector<'a> {
    fn new(world: &'a World, prefix: &'a str, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            world,
            indexed_prefix: key(prefix),
            names: BTreeMap::new(),
            cancellation: Cancellation::new(cancelled),
        }
    }

    /// Generated methods supersede external signatures but coexist with values.
    fn collect_state_methods(&mut self, receiver_name: &str, language: crate::SourceLanguage) {
        let receiver = Type::Script(receiver_name.into());
        for candidate in
            crate::intrinsics::intrinsic_candidates(&receiver, language, &self.indexed_prefix)
        {
            let entries = self
                .names
                .entry(key(symbol_name(&candidate.symbol)))
                .or_default();
            if entries
                .iter()
                .any(|item| matches!(item.symbol, Symbol::Local { .. } | Symbol::Parameter { .. }))
            {
                continue;
            }
            entries.retain(|item| {
                matches!(
                    item.symbol,
                    Symbol::Member {
                        namespace: MemberNamespace::Property | MemberNamespace::Variable,
                        ..
                    }
                )
            });
            entries.push(candidate);
        }
    }

    /// Collect locals using the shared shadowing map and cancellation batches.
    fn collect_locals(
        &mut self,
        file: FileId,
        facts: &AnalyzedUnit,
        root: &SyntaxNode,
        owner: Option<&MemberFact>,
        byte: usize,
    ) -> Result<(), AnalysisCancelled> {
        for declaration in &facts.script.declarations {
            self.cancellation.check()?;
            let name_key = key(symbol_name(&declaration.symbol));
            if !name_key.starts_with(&self.indexed_prefix) {
                continue;
            }
            let (Symbol::Local {
                owner: local_owner, ..
            }
            | Symbol::Parameter {
                owner: local_owner, ..
            }) = &declaration.symbol
            else {
                continue;
            };
            if !owner.is_some_and(|item| &item.symbol == local_owner.as_ref())
                || declaration.span.range.start > byte
            {
                continue;
            }
            if matches!(declaration.symbol, Symbol::Local { .. }) {
                let block = declaration
                    .span
                    .range
                    .start
                    .try_into()
                    .ok()
                    .and_then(|offset| {
                        root.token_at_offset(offset)
                            .right_biased()?
                            .parent()?
                            .ancestors()
                            .find(|node| {
                                let at = span(file, node);
                                node.kind() == SyntaxKind::Block
                                    && at.range.start <= declaration.span.range.start
                                    && declaration.span.range.end <= at.range.end
                            })
                    });
                if block.is_some_and(|node| {
                    let at = span(file, &node);
                    byte < at.range.start || byte > at.range.end
                }) {
                    continue;
                }
            }
            self.names.insert(
                name_key,
                vec![crate::CompletionCandidate {
                    spelling: None,
                    extension: None,
                    symbol: declaration.symbol.clone(),
                    ty: declaration.ty.clone(),
                    definition: Some(declaration.span),
                }],
            );
        }
        Ok(())
    }

    /// Collect members using the shared shadowing map and cancellation batches.
    fn collect_members(
        &mut self,
        receiver_name: &str,
        state: Option<&str>,
        receiver: Option<ReceiverKind>,
        globals_only: bool,
        usage: Usage,
    ) -> Result<(), AnalysisCancelled> {
        let mut lineage = Some(key(receiver_name));
        let mut visited = BTreeSet::new();
        let mut possible = BTreeSet::new();
        while let Some(script_key) = lineage {
            self.cancellation.check()?;
            if !visited.insert(script_key.clone()) {
                break;
            }
            let Some(script) = self.world.scripts.get(&script_key) else {
                break;
            };
            for members in [
                &script.members.properties,
                &script.members.fields,
                &script.members.callables,
            ] {
                for (name, _) in prefix_entries(members, &self.indexed_prefix) {
                    self.cancellation.check()?;
                    possible.insert(name.as_str());
                }
            }
            if receiver.is_none() {
                for state in script.states.values() {
                    self.cancellation.check()?;
                    for (name, _) in prefix_entries(state, &self.indexed_prefix) {
                        self.cancellation.check()?;
                        possible.insert(name.as_str());
                    }
                }
            }
            lineage = script.parent.as_ref().map(|parent| key(parent));
        }
        for member_name in possible {
            self.cancellation.check()?;
            if self.names.contains_key(member_name) {
                continue;
            }
            let selected = state.filter(|_| receiver.is_none()).and_then(|state| {
                lookup_state_member(self.world, receiver_name, state, member_name)
            });
            let callable =
                selected.or_else(|| lookup_callable_member(self.world, receiver_name, member_name));
            let ordinary = if globals_only || receiver == Some(ReceiverKind::Parent) {
                None
            } else {
                lookup_member(self.world, receiver_name, member_name, receiver).filter(|(_, m)| {
                    (m.kind == super::MemberKind::Property
                        && usage.permits(m.property.readable(), !m.property.read_only()))
                        || (m.kind == super::MemberKind::Variable
                            && matches!(receiver, None | Some(ReceiverKind::SelfRef)))
                })
            };
            for (script, member) in ordinary.into_iter().chain(callable.filter(|(_, m)| {
                if usage != Usage::Read {
                    false
                } else if globals_only {
                    m.global
                } else {
                    receiver.is_none() || !m.global
                }
            })) {
                let candidate = {
                    let symbol = if let Some(state) = state.filter(|_| {
                        selected.is_some() && member.kind.namespace() == MemberNamespace::Callable
                    }) {
                        Symbol::StateMember {
                            script: script.name.clone(),
                            state: state.to_owned(),
                            name: member.name.clone(),
                        }
                    } else {
                        Symbol::Member {
                            namespace: member.kind.namespace(),
                            script: script.name.clone(),
                            name: member.name.clone(),
                        }
                    };
                    crate::CompletionCandidate {
                        spelling: None,
                        extension: None,
                        symbol,
                        ty: member.ty.clone(),
                        definition: member.definition,
                    }
                };
                self.names
                    .entry(member_name.to_owned())
                    .or_default()
                    .push(candidate);
            }
        }
        Ok(())
    }

    /// Collect globals using the shared shadowing map and cancellation batches.
    fn collect_globals(
        &mut self,
        imports: &[folio_papyrus::LocatedDeclaration],
    ) -> Result<(), AnalysisCancelled> {
        for (script_key, script) in self.world.scripts.matching(&self.indexed_prefix) {
            self.cancellation.check()?;
            self.names.entry(script_key.clone()).or_insert_with(|| {
                vec![crate::CompletionCandidate {
                    spelling: None,
                    extension: None,
                    symbol: Symbol::Script(script.name.clone()),
                    ty: Type::Script(script.name.clone()),
                    definition: script.definition,
                }]
            });
        }
        let mut imported: BTreeMap<String, Vec<(&ScriptInfo, &MemberInfo)>> = BTreeMap::new();
        for declaration in imports {
            self.cancellation.check()?;
            let Declaration::Import { name: import } = &declaration.declaration else {
                continue;
            };
            let mut lineage = Some(key(import));
            let mut visited = BTreeSet::new();
            let mut member_names = BTreeSet::new();
            while let Some(script_key) = lineage {
                self.cancellation.check()?;
                if !visited.insert(script_key.clone()) {
                    break;
                }
                let Some(script) = self.world.scripts.get(&script_key) else {
                    break;
                };
                for (name, _) in prefix_entries(&script.members.callables, &self.indexed_prefix) {
                    self.cancellation.check()?;
                    member_names.insert(name.as_str());
                }
                lineage = script.parent.as_ref().map(|parent| key(parent));
            }
            for member_name in member_names {
                self.cancellation.check()?;
                if let Some((owner, member)) =
                    lookup_callable_member(self.world, import, member_name)
                    && member.global
                {
                    imported
                        .entry(member_name.to_owned())
                        .or_default()
                        .push((owner, member));
                }
            }
        }
        for (name_key, items) in imported {
            self.cancellation.check()?;
            if let [(owner, member)] = items.as_slice() {
                self.names.entry(name_key).or_insert_with(|| {
                    vec![crate::CompletionCandidate {
                        spelling: None,
                        extension: None,
                        symbol: Symbol::Member {
                            namespace: member.kind.namespace(),
                            script: owner.name.clone(),
                            name: member.name.clone(),
                        },
                        ty: member.ty.clone(),
                        definition: member.definition,
                    }]
                });
            }
        }
        Ok(())
    }
}

/// Normalized keys place every prefix match in one contiguous ordered range.
pub(super) fn prefix_entries<'a, T>(
    entries: &'a BTreeMap<String, T>,
    prefix: &'a str,
) -> impl Iterator<Item = (&'a String, &'a T)> {
    use std::ops::Bound::{Included, Unbounded};
    entries
        .range::<str, _>((Included(prefix), Unbounded))
        .take_while(move |(name, _)| name.starts_with(prefix))
}

fn symbol_name(symbol: &Symbol) -> &str {
    match symbol {
        Symbol::SelfReceiver { .. } => "Self",
        Symbol::ParentReceiver { .. } => "Parent",
        Symbol::Script(name)
        | Symbol::Intrinsic { name }
        | Symbol::Member { name, .. }
        | Symbol::Enum { name, .. }
        | Symbol::Variant { name, .. }
        | Symbol::ModEvent { name, .. }
        | Symbol::Form { name, .. }
        | Symbol::StateMember { name, .. }
        | Symbol::State { name, .. }
        | Symbol::PropertyAccessor { name, .. }
        | Symbol::Parameter { name, .. }
        | Symbol::Local { name, .. } => name,
    }
}

#[cfg(test)]
mod tests;
