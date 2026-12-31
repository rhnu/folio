//! Validate type, inheritance and state contracts against the selected script set.
use super::{
    AnalysisCancelled, AnalysisView, Arc, BTreeMap, Diagnostic, HashSet, MemberInfo, MemberKind,
    OwnerId, PapyrusDialect, ParameterDefault, ScriptInfo, Severity, Symbol, Type, WorkingAnalysis,
    World,
    cancellation::{Cancellation, checkpoint},
    diagnostic, key, known_type,
};

impl AnalysisView {
    /// Whether the selected declaration identifies an instance method or event.
    #[must_use]
    pub fn is_instance_callable(&self, symbol: &Symbol) -> bool {
        self.semantic().world.instance_callable(symbol).is_some()
    }

    /// Compare a candidate in a selected descendant or state with its instance
    /// contract. The caller selects the family and excludes the declaration itself.
    #[must_use]
    pub fn compatible_implementation(&self, target: &Symbol, candidate: &Symbol) -> bool {
        let world = &self.semantic().world;
        let Some((name, contract)) = world.instance_callable(target) else {
            return false;
        };
        let Some((other, member)) = world.instance_callable(candidate) else {
            return false;
        };
        name.eq_ignore_ascii_case(other)
            && matches_contract(member, contract, &mut Cancellation::new(&|| false))
                .unwrap_or(false)
    }
}

impl World {
    fn instance_callable<'a>(&self, symbol: &'a Symbol) -> Option<(&'a str, &MemberInfo)> {
        let (script, state, name) = match symbol {
            Symbol::Member {
                script,
                namespace: folio_hir::MemberNamespace::Callable,
                name,
            } => (script, None, name),
            Symbol::StateMember {
                script,
                state,
                name,
            } => (script, Some(state.as_str()), name),
            _ => return None,
        };
        let owner = self.scripts.get(&key(script))?;
        let declared = match state {
            Some(state) => owner
                .states
                .get(&key(state))
                .and_then(|members| members.get(&key(name))),
            None => owner.members.callables.get(&key(name)),
        };
        let member = declared.or_else(|| self.reed_callable(&owner.name, state, name))?;
        (!member.global && member.kind != MemberKind::UnknownCallable).then_some((name, member))
    }
}

/// Recheck only the requested roots. Name and ancestor lookup still need the entire world.
pub(super) fn validate_world(
    world: &World,
    analysis: &mut WorkingAnalysis,
    roots: &BTreeMap<OwnerId, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AnalysisCancelled> {
    let mut checks = Cancellation::new(cancelled);
    for (&owner, script_key) in roots {
        checks.check()?;
        let script = &world.scripts.sources[script_key];
        let file_analysis = analysis
            .units
            .get_mut(&owner)
            .expect("source file script identities refer to initialized analysis files");
        // Reed checks its full set of properties before projecting the
        // Papyrus API, including restricted accessors and editor-only names.
        let papyrus = file_analysis.source_script().language != folio_hir::SourceLanguage::Reed;
        let diagnostics = &mut file_analysis.diagnostics;
        let ancestry = collect_ancestry(world, script, None, &mut checks)?;
        validate_contracts(script, &ancestry.parents, papyrus, diagnostics, &mut checks)?;
        if let Some(parent) = &script.parent
            && let Some(parent_ref) = &file_analysis.script.parent
        {
            if ancestry.parents.is_empty() {
                diagnostics.push(diagnostic(
                    "semantic.unknown-parent",
                    format!("unknown parent {parent}"),
                    parent_ref.span,
                ));
            } else if ancestry.cyclic {
                diagnostics.push(diagnostic(
                    "semantic.inheritance-cycle",
                    "inheritance cycle",
                    parent_ref.span,
                ));
            }
        }
        validate_member_types(world, script, diagnostics, &mut checks)?;
    }
    checkpoint(cancelled)
}

/// External signatures can depend on declarations inherited from source ancestors.
pub(super) fn validate_external_script(
    world: &World,
    script: &ScriptInfo,
    ancestors: &mut BTreeMap<String, Arc<ScriptInfo>>,
    diagnostics: &mut Vec<Diagnostic>,
    checks: &mut Cancellation<'_>,
) -> Result<(), AnalysisCancelled> {
    let ancestry = collect_ancestry(world, script, Some(ancestors), checks)?;
    validate_contracts(script, &ancestry.parents, true, diagnostics, checks)?;
    if let Some(parent) = &script.parent
        && ancestry.parents.is_empty()
    {
        diagnostics.push(Diagnostic::new(
            "semantic.unknown-parent",
            Severity::Error,
            format!(
                "external script {} has unknown parent {parent}",
                script.name
            ),
        ));
    }
    if ancestry.cyclic {
        diagnostics.push(Diagnostic::new(
            "semantic.inheritance-cycle",
            Severity::Error,
            format!(
                "external script {} participates in an inheritance cycle",
                script.name
            ),
        ));
    }
    validate_member_types(world, script, diagnostics, checks)
}

struct Ancestry<'a> {
    parents: Vec<&'a ScriptInfo>,
    cyclic: bool,
}

/// One nearest-first walk serves every property, override, and state contract on a script.
fn collect_ancestry<'a>(
    world: &'a World,
    script: &ScriptInfo,
    mut source_ancestors: Option<&mut BTreeMap<String, Arc<ScriptInfo>>>,
    checks: &mut Cancellation<'_>,
) -> Result<Ancestry<'a>, AnalysisCancelled> {
    let mut parents = Vec::new();
    let mut visited = HashSet::new();
    let mut current = script.parent.as_deref();
    while let Some(name) = current {
        checks.check()?;
        let name = key(name);
        let Some(parent) = world.scripts.get(&name) else {
            break;
        };
        if !visited.insert(&parent.name) {
            return Ok(Ancestry {
                parents,
                cyclic: true,
            });
        }
        if let Some(inputs) = &mut source_ancestors
            && parent.definition.is_some()
        {
            inputs.entry(name).or_insert_with(|| Arc::clone(parent));
        }
        parents.push(parent.as_ref());
        current = parent.parent.as_deref();
    }
    Ok(Ancestry {
        parents,
        cyclic: false,
    })
}

fn validate_member_types(
    world: &World,
    script: &ScriptInfo,
    diagnostics: &mut Vec<Diagnostic>,
    checks: &mut Cancellation<'_>,
) -> Result<(), AnalysisCancelled> {
    for member in script
        .members
        .values()
        .chain(script.states.values().flat_map(|members| members.values()))
    {
        for ty in std::iter::once(&member.ty).chain(member.parameters.iter().map(|(_, ty, _)| ty)) {
            checks.check()?;
            if known_type(world, ty) {
                continue;
            }
            diagnostics.push(match member.definition {
                Some(at) => diagnostic("semantic.unknown-type", format!("unknown type {ty:?}"), at),
                None => Diagnostic::new(
                    "semantic.unknown-type",
                    Severity::Error,
                    format!(
                        "external member {}.{} has unknown type {ty:?}",
                        script.name, member.name
                    ),
                ),
            });
        }
    }
    Ok(())
}

/// Literal defaults do not depend on the source-selected inheritance world.
pub(super) fn validate_external_defaults(script: &ScriptInfo, diagnostics: &mut Vec<Diagnostic>) {
    for member in script
        .members
        .values()
        .chain(script.states.values().flat_map(|members| members.values()))
    {
        for (name, ty, default) in &member.parameters {
            if let ParameterDefault::Literal(text) = default
                && !constant_matches_type(text, ty, script.dialect)
            {
                let actual = Type::of_literal(text);
                diagnostics.push(Diagnostic::new(
                        "semantic.parameter-default-type", Severity::Error,
                        format!("external {}.{} default for {name} is not a valid {ty:?} literal (found {actual:?})", script.name, member.name),
                    ));
            }
        }
    }
}

/// Inherited contracts are checked even when no body or caller exists.
fn validate_contracts(
    script: &ScriptInfo,
    parents: &[&ScriptInfo],
    check_properties: bool,
    diagnostics: &mut Vec<Diagnostic>,
    checks: &mut Cancellation<'_>,
) -> Result<(), AnalysisCancelled> {
    let mut report = |code: &'static str, member: &MemberInfo, message: String| {
        diagnostics.push(match member.definition {
            Some(at) => diagnostic(code, message, at),
            None => Diagnostic::new(
                code,
                Severity::Error,
                format!("external script {}: {message}", script.name),
            ),
        });
    };
    if check_properties {
        for (name, member) in &script.members.properties {
            checks.check()?;
            for parent in parents {
                checks.check()?;
                if parent.members.properties.contains_key(name)
                    || parent.members.reserved_properties.contains(name)
                {
                    report(
                        "semantic.property-override",
                        member,
                        format!(
                            "inherited property {}.{} cannot be redefined",
                            parent.name, member.name
                        ),
                    );
                    break;
                }
            }
        }
    }
    for (name, member) in &script.members.callables {
        checks.check()?;
        if script.dialect.is_state_callback(&member.name) {
            if valid_lifecycle(member) {
                continue;
            }
            report(
                "semantic.state-contract",
                member,
                format!(
                    "{} must be an instance event without parameters",
                    member.name
                ),
            );
        } else if member.definition.is_none() && !member.global {
            // Source overrides also pass through target lowering. Dependencies never do.
            for parent in parents {
                checks.check()?;
                if let Some(base) = parent.members.callables.get(name)
                    && !base.global
                    && !matches_contract(member, base, checks)?
                {
                    report(
                        "semantic.state-contract",
                        member,
                        format!(
                            "{} does not match its inherited instance signature",
                            member.name
                        ),
                    );
                    break;
                }
            }
        }
    }
    for (state, members) in &script.states {
        checks.check()?;
        for (name, member) in members {
            checks.check()?;
            let valid = if script.dialect.is_state_callback(&member.name) {
                valid_lifecycle(member)
            } else {
                matches_empty_state(script, parents, name, member, checks)?
            };
            if member.global || !valid {
                report(
                    "semantic.state-contract",
                    member,
                    format!(
                        "state {state} callable {} requires a matching instance declaration in the empty state",
                        member.name
                    ),
                );
            }
        }
    }
    Ok(())
}

/// A PEX member can confirm the signature while leaving the callable kind unknown.
/// In that case continue to the nearest ancestor that actually identifies the kind.
fn matches_empty_state(
    script: &ScriptInfo,
    parents: &[&ScriptInfo],
    name: &str,
    member: &MemberInfo,
    checks: &mut Cancellation<'_>,
) -> Result<bool, AnalysisCancelled> {
    let mut found = false;
    for owner in std::iter::once(script).chain(parents.iter().copied()) {
        checks.check()?;
        let Some(contract) = owner
            .members
            .callables
            .get(name)
            .filter(|item| !item.global)
        else {
            continue;
        };
        if !matches_contract(member, contract, checks)? {
            return Ok(false);
        }
        if contract.kind != MemberKind::UnknownCallable
            || member.kind == MemberKind::UnknownCallable
        {
            return Ok(true);
        }
        found = true;
    }
    Ok(found)
}

/// Skyrim permits an inherited event to be implemented as a void instance
/// function and vice versa. Dependencies include both CK source declarations
/// and untagged PEX callables. Validate their dispatch shape without requiring
/// a keyword match. Compiling a new source override still needs a known kind.
fn matches_contract(
    member: &MemberInfo,
    contract: &MemberInfo,
    checks: &mut Cancellation<'_>,
) -> Result<bool, AnalysisCancelled> {
    let compatible_kind = member.definition.is_none() || member.kind == contract.kind;
    if !compatible_kind
        || !member.ty.same_type(&contract.ty)
        || member.parameters.len() != contract.parameters.len()
    {
        return Ok(false);
    }
    for (actual, expected) in member.parameters.iter().zip(&contract.parameters) {
        checks.check()?;
        if !actual.1.same_type(&expected.1) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn valid_lifecycle(member: &MemberInfo) -> bool {
    matches!(member.kind, MemberKind::Event | MemberKind::UnknownCallable)
        && !member.global
        && member.ty == Type::Void
        && member.parameters.is_empty()
}

fn constant_matches_type(text: &folio_hir::Constant, ty: &Type, dialect: PapyrusDialect) -> bool {
    fn spelling(ty: &Type) -> String {
        match ty {
            Type::Void => "void".into(),
            Type::Int | Type::Enum { .. } => "int".into(),
            Type::Float => "float".into(),
            Type::Bool => "bool".into(),
            Type::String => "string".into(),
            Type::Script(name) => name.clone(),
            Type::Array(element) => format!("{}[]", spelling(element)),
            Type::Nullable(element) => spelling(element),
            Type::None => "none".into(),
            Type::Never | Type::Error => String::new(),
        }
    }
    matches!(ty, Type::Error) || text.matches_type(&spelling(ty), dialect)
}
