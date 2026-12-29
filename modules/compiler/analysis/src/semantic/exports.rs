//! Materialize HIR dependencies for the source bodies that require binding.
use std::collections::HashMap;

use super::{
    AnalysisCancelled, Arc, BTreeMap, Diagnostic, HashSet, HirMemberKind, MemberFact, MemberInfo,
    MemberKind, OwnerId, Severity, SourceSpan, Symbol, TextRange, WorkingAnalysis, World,
    cancellation::Cancellation, key, pipeline::parameter_facts,
};

/// Export inherited members before the next analysis phase.
pub(super) fn export_inherited_members(
    analysis: &mut WorkingAnalysis,
    world: &World,
    roots: &BTreeMap<OwnerId, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AnalysisCancelled> {
    let mut checks = Cancellation::new(cancelled);
    // Export the resolved ancestor layout once, so lowering never reopens source or external declarations.
    for (&unit, script_key) in roots {
        checks.check()?;
        let mut inherited = Vec::new();
        let mut seen = HashSet::new();
        let mut uncertain_overrides = HashSet::new();
        let mut override_diagnostics = Vec::new();
        let mut current = world
            .scripts
            .get(script_key)
            .and_then(|script| script.parent.as_deref());
        while let Some(parent_name) = current {
            checks.check()?;
            let parent_key = key(parent_name);
            if !seen.insert(parent_key.clone()) {
                break;
            }
            let Some(parent) = world.scripts.get(&parent_key) else {
                break;
            };
            current = parent.parent.as_deref();
            if let Some(parent_id) = analysis.index.scripts.get(&parent_key) {
                inherited.push(Arc::clone(
                    &analysis.units[parent_id].source_script().members,
                ));
                continue;
            }
            // Only external declarations can have an unknown callable kind.
            for member in analysis.units[&unit].script.members.iter() {
                checks.check()?;
                if !matches!(member.kind, HirMemberKind::Function { .. }) {
                    continue;
                }
                let (identity, inherited_member) = match &member.symbol {
                    Symbol::Member { name, .. } => {
                        (key(name), parent.members.callables.get(&key(name)))
                    },
                    Symbol::StateMember { state, name, .. } => (
                        format!("{}:{}", key(state), key(name)),
                        parent
                            .states
                            .get(&key(state))
                            .and_then(|members| members.get(&key(name))),
                    ),
                    _ => continue,
                };
                if inherited_member.is_some_and(|item| item.kind == MemberKind::UnknownCallable)
                    && uncertain_overrides.insert(identity)
                {
                    override_diagnostics.push(
                        Diagnostic::new(
                            "semantic.override-ambiguous",
                            Severity::Error,
                            "cannot override a declaration whose event/function kind is unknown",
                        )
                        .at(member.span),
                    );
                }
            }
            let at = analysis.units[&unit].script.parent.as_ref().map_or(
                SourceSpan {
                    file: unit.file,
                    range: TextRange { start: 0, end: 0 },
                },
                |name| name.span,
            );
            let mut members = Vec::new();
            for member in parent.members.values() {
                checks.check()?;
                members.push(external_member_fact(
                    member,
                    Symbol::Member {
                        namespace: member.kind.namespace(),
                        script: parent.name.clone(),
                        name: member.name.clone(),
                    },
                    at,
                ));
            }
            inherited.push(Arc::new(members));
        }
        analysis
            .units
            .get_mut(&unit)
            .expect("roots only contains initialized source files")
            .script
            .ancestor_members = inherited;
        analysis
            .units
            .get_mut(&unit)
            .expect("roots only contains initialized source files")
            .diagnostics
            .extend(override_diagnostics);
    }
    Ok(())
}

/// Export referenced members before the next analysis phase.
pub(super) fn export_referenced_members(
    analysis: &mut WorkingAnalysis,
    world: &World,
    roots: &BTreeMap<OwnerId, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AnalysisCancelled> {
    use std::collections::hash_map::Entry;

    use folio_hir::SymbolKey;
    let mut checks = Cancellation::new(cancelled);
    let mut source_members = HashMap::new();
    let mut exports = Vec::new();
    let runtime = roots.iter().map(|(&unit, name)| (unit, name.as_str()));
    for (unit, script_key) in runtime.chain(world.folio.module_owners()) {
        checks.check()?;
        let script = &analysis.units[&unit].script;
        let mut seen = HashSet::new();
        let mut referenced = Vec::new();
        for (_, fact) in script.expressions() {
            checks.check()?;
            let Some(binding) = &fact.binding else {
                continue;
            };
            let symbol = &binding.symbol;
            let (Symbol::Member {
                script: owner,
                name,
                ..
            }
            | Symbol::StateMember {
                script: owner,
                name,
                ..
            }) = symbol
            else {
                continue;
            };
            if owner.eq_ignore_ascii_case(script_key) {
                continue;
            }
            // A script with no cross-references never needs a member set.
            if seen.is_empty() {
                for member in script.members.iter().chain(script.inherited_members()) {
                    checks.check()?;
                    seen.insert(SymbolKey::new(&member.symbol));
                }
            }
            let identity = SymbolKey::new(symbol);
            if !seen.insert(identity.clone()) {
                continue;
            }
            let Some(owner) = world.scripts.get(&key(owner)) else {
                continue;
            };
            if let Some(&source_id) = analysis.index.scripts.get(&key(&owner.name)) {
                // Index only the source owners actually referenced by changed callers.
                let members = match source_members.entry(source_id) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let mut index = HashMap::new();
                        for member in analysis.units[&source_id].source_script().members.iter() {
                            checks.check()?;
                            index.insert(SymbolKey::new(&member.symbol), member);
                        }
                        entry.insert(index)
                    },
                };
                if let Some(source) = members.get(&identity) {
                    referenced.push((*source).clone());
                    continue;
                }
            }
            let members = match symbol {
                Symbol::Member { namespace, .. } => owner.members.in_namespace(*namespace),
                Symbol::StateMember { state, .. } => {
                    let Some(members) = owner.states.get(&key(state)) else {
                        continue;
                    };
                    members
                },
                _ => continue,
            };
            if let Some(member) = members.get(&key(name)) {
                referenced.push(external_member_fact(
                    member,
                    symbol.clone(),
                    binding.name.span,
                ));
            }
        }
        exports.push((unit, referenced));
    }
    for (unit, referenced) in exports {
        analysis
            .units
            .get_mut(&unit)
            .expect("initialized script")
            .script
            .referenced_members = referenced;
    }
    Ok(())
}

/// Project external declaration facts without reopening API source data.
pub(super) fn external_member_fact(
    member: &MemberInfo,
    symbol: Symbol,
    at: SourceSpan,
) -> MemberFact {
    MemberFact {
        symbol,
        kind: match member.kind {
            MemberKind::Variable => HirMemberKind::Variable,
            MemberKind::Property => HirMemberKind::Property {
                auto: member.property.auto(),
                read_only: member.property.read_only(),
            },
            MemberKind::UnknownCallable => HirMemberKind::UnknownCallable {
                global: member.global,
            },
            MemberKind::Function | MemberKind::Event => HirMemberKind::Function {
                event: member.kind == MemberKind::Event,
                global: member.global,
                native: member.native,
            },
        },
        ty: member.ty.clone(),
        parameters: parameter_facts(member, |_| at),
        flags: Vec::new(),
        initial_literal: None,
        span: at,
    }
}
