//! Bind one source member against the actual interface of an existing script.
use folio_hir::MemberNamespace;
use folio_papyrus::PapyrusDialect;
use folio_source::{Revision, SourceSpan};

use super::{
    AnalysisView, Arc, Diagnostic, ExpressionKind, ExternalScript, FileId, HashSet, HirMemberKind,
    MemberInfo, MemberKind, Script, ScriptInfo, Severity, Signatures, Symbol, Type, UnitAnalysis,
    World, analyze_file, collect_signatures, diagnostic, exports::external_member_fact, key,
    known_type, script_from_external,
};
use crate::AnalysisHost;

impl AnalysisView {
    /// Bind an isolated declaration and its body in the selected project. The owner
    /// replaces any same-name source or dependency for this query alone. Its other
    /// members contribute signatures, never bodies or synthetic source stubs.
    ///
    /// # Errors
    /// Rejects invalid source, ambiguous contracts and missing declarations needed by the body.
    ///
    /// # Panics
    /// Panics if the immutable host loses the sole inserted file or cancels an unconditional query.
    pub fn analyze_member(
        &self,
        owner: &ExternalScript,
        dialect: PapyrusDialect,
        file: FileId,
        source: Arc<str>,
    ) -> Result<(Script, Vec<Diagnostic>), Vec<Diagnostic>> {
        let mut fragment = AnalysisHost::new();
        fragment.set_user_flags(self.user_flags().to_vec());
        fragment.set_fill_missing_arguments(self.fill_missing_arguments());
        fragment
            .upsert(file, Revision(1), source, dialect)
            .map_err(|cause| failure(format!("invalid member source: {cause:?}")))?;
        let view = fragment.view();
        let mut inputs = collect_signatures(&view, &|| false)
            .expect("unconditional signature collection cannot be cancelled");
        let mut result = inputs
            .analysis
            .units
            .remove(&super::OwnerId::papyrus(file))
            .expect("the isolated view contains one file");
        if has_errors(&result) {
            return Err(result.diagnostics);
        }
        if !result
            .script
            .name
            .as_ref()
            .is_some_and(|name| name.text.eq_ignore_ascii_case(&owner.name))
            || result
                .script
                .members
                .iter()
                .filter(|m| matches!(m.kind, HirMemberKind::Function { .. }))
                .count()
                != 1
        {
            return Err(failure(
                "expected a single source member for the selected script",
            ));
        }

        let mut project = collect_signatures(self, &|| false)
            .expect("unconditional signature collection cannot be cancelled");
        let world = &mut project.world;
        let script_key = key(&owner.name);
        let mut host = script_from_external(owner, dialect);
        // A binary does not encode parameter defaults or an event/function distinction.
        // Only restore these facts from matching declarations selected by this project.
        if let Some(declared) = world.scripts.get(&script_key)
            && host.parent.as_deref().map(key) == declared.parent.as_deref().map(key)
        {
            restore_signatures(&mut host, declared, dialect);
        }
        inspect_host(world, &host, &mut result);
        world.scripts.insert(script_key.clone(), Arc::new(host));
        let root = view
            .parse(file)
            .expect("the isolated view contains one file")
            .syntax();
        analyze_file(&view, world, file, &script_key, &root, &mut result, &|| {
            false
        })
        .expect("unconditional member binding cannot be cancelled");
        validate_used_signatures(&project, &script_key, &mut result);
        if !has_errors(&result) {
            validate_referenced_types(&project.world, &mut result);
        }
        if has_errors(&result) {
            Err(result.diagnostics)
        } else {
            Ok((result.script, result.diagnostics))
        }
    }
}

fn failure(message: impl Into<String>) -> Vec<Diagnostic> {
    vec![Diagnostic::new(
        "semantic.member-input",
        Severity::Error,
        message,
    )]
}

fn has_errors(result: &UnitAnalysis) -> bool {
    result
        .diagnostics
        .iter()
        .any(|entry| entry.severity == Severity::Error)
}

fn restore_signatures(host: &mut ScriptInfo, declared: &ScriptInfo, dialect: PapyrusDialect) {
    let restore = |member: &mut MemberInfo, original: &MemberInfo| {
        if member.global == original.global
            && member.native == original.native
            && member.ty.same_type(&original.ty)
            && member.parameters.len() == original.parameters.len()
            && member
                .parameters
                .iter()
                .zip(&original.parameters)
                .all(|(left, right)| left.1.same_type(&right.1))
        {
            member.kind = original.kind;
            member.definition = original.definition;
            // Equal types alone cannot disambiguate a reordered pair of named
            // parameters. Compiler-private slots, on the other hand, have only
            // an ordinal by which to recover a source name.
            if member
                .parameters
                .iter()
                .zip(&original.parameters)
                .all(|(left, right)| {
                    !dialect.is_identifier(&left.0) || left.0.eq_ignore_ascii_case(&right.0)
                })
            {
                member.parameters.clone_from(&original.parameters);
            }
        }
    };
    for (name, member) in &mut host.members.callables {
        if let Some(original) = declared.members.callables.get(name) {
            restore(member, original);
        }
    }
    for (state, members) in &mut host.states {
        if let Some(originals) = declared.states.get(state) {
            for (name, member) in members {
                if let Some(original) = originals.get(name) {
                    restore(member, original);
                }
            }
        }
    }
}

fn inspect_host(world: &World, host: &ScriptInfo, result: &mut UnitAnalysis) {
    let script = &mut result.script;
    let at = script
        .name
        .as_ref()
        .expect("the selected script has a header")
        .span;
    let mut current = host.parent.as_deref();
    let mut visited = HashSet::from([key(&host.name)]);
    while let Some(name) = current {
        let owner = key(name);
        if !visited.insert(owner.clone()) {
            result.diagnostics.push(diagnostic(
                "semantic.inheritance-cycle",
                "inheritance cycle",
                at,
            ));
            return;
        }
        let Some(parent) = world.scripts.get(&owner) else {
            result.diagnostics.push(diagnostic(
                "semantic.unknown-parent",
                format!("unknown parent {name}"),
                at,
            ));
            return;
        };
        script.ancestor_members.push(Arc::new(
            parent
                .members
                .values()
                .map(|member| {
                    let symbol = Symbol::Member {
                        script: parent.name.clone(),
                        name: member.name.clone(),
                        namespace: member.kind.namespace(),
                    };
                    external_member_fact(member, symbol, at)
                })
                .collect(),
        ));
        current = parent.parent.as_deref();
    }
    for member in script.members.iter() {
        let HirMemberKind::Function { event, .. } = member.kind else {
            continue;
        };
        if let Some(contract) = callable_contract(host, &member.symbol)
            && contract.kind != MemberKind::UnknownCallable
            && event != (contract.kind == MemberKind::Event)
        {
            result.diagnostics.push(diagnostic(
                "semantic.member-kind",
                format!(
                    "{} conflicts with the declared event/function kind",
                    contract.name
                ),
                member.span,
            ));
        }
    }
}

fn callable_contract<'a>(host: &'a ScriptInfo, symbol: &Symbol) -> Option<&'a MemberInfo> {
    match symbol {
        Symbol::Member {
            namespace: MemberNamespace::Callable,
            name,
            ..
        } => host.members.callables.get(&key(name)),
        Symbol::StateMember { state, name, .. } => host
            .states
            .get(&key(state))
            .and_then(|members| members.get(&key(name)))
            .filter(|entry| entry.kind != MemberKind::UnknownCallable)
            .or_else(|| host.members.callables.get(&key(name))),
        _ => None,
    }
}

/// Recovery keeps one of two conflicting signatures for editor queries.
/// Reject its use in a patch without requiring unrelated bodies to compile.
fn validate_used_signatures(project: &Signatures<'_>, script_key: &str, result: &mut UnitAnalysis) {
    let world = &project.world;
    let host = &world.scripts[script_key];
    let mut errors = super::HashMap::new();
    let source_issues = project
        .analysis
        .units
        .values()
        .flat_map(|unit| &unit.diagnostics);
    for issue in source_issues.chain(world.folio.signature_diagnostics()) {
        if issue.severity == Severity::Error
            && let Some(at) = issue.primary
        {
            let retained = world.signature_owners.get(&at).copied().unwrap_or(at);
            errors.entry(retained).or_insert_with(Vec::new).push(issue);
        }
    }
    if errors.is_empty() {
        return;
    }
    let mut check = |definition: Option<SourceSpan>, at| {
        let Some(issues) = definition.and_then(|span| errors.remove(&span)) else {
            return;
        };
        for error in issues {
            let mut issue = error.clone();
            if let Some(span) = issue.primary.replace(at) {
                issue.related.push(super::RelatedLocation {
                    span,
                    message: "invalid project declaration".into(),
                });
            }
            result.diagnostics.push(issue);
        }
    };
    for member in result.script.members.iter() {
        if let Some(contract) = callable_contract(host, &member.symbol) {
            check(contract.definition, member.span);
        }
    }
    for (_, expression) in result.script.expressions() {
        if let Some(binding) = &expression.binding
            && matches!(
                binding.symbol,
                Symbol::Member { .. } | Symbol::StateMember { .. }
            )
        {
            check(binding.definition, binding.name.span);
        }
    }
}

/// Unrelated host methods can refer to absent SDKs. Only types actually used by
/// this signature, expressions or call operands need to be available here.
fn validate_referenced_types(world: &World, result: &mut UnitAnalysis) {
    let mut seen = HashSet::new();
    let mut check = |ty: &Type, at| {
        if !matches!(ty, Type::None) && !known_type(world, ty) && seen.insert(ty.clone()) {
            result.diagnostics.push(diagnostic(
                "semantic.unknown-type",
                format!("unknown type {ty:?} in replacement"),
                at,
            ));
        }
    };
    for member in result.script.members.iter() {
        check(&member.ty, member.span);
        for parameter in &member.parameters {
            check(&parameter.ty, parameter.span);
        }
    }
    for (_, expression) in result.script.expressions() {
        check(&expression.ty, expression.span);
        if let ExpressionKind::Call {
            target: Some(target),
            ..
        } = &expression.kind
        {
            for ty in &target.parameters {
                check(ty, expression.span);
            }
        }
    }
}
