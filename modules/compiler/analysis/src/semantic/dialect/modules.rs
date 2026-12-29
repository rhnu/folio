//! Bind compile-time module functions to each consuming script. The original
//! definitions remain the only source declarations used by the editor.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use folio_hir::{DefId, Dispatch, ReceiverKind};

use super::{
    super::cancellation::Cancellation, AnalysisCancelled, Body, ExpressionKind, HirMemberKind,
    InlinePolicy, MemberId, MemberNamespace, RelatedLocation, SourceSpan, Statement, Symbol,
    WorkingAnalysis, World, diagnostic,
};

#[derive(Clone, Copy)]
struct Call {
    target: DefId,
    site: SourceSpan,
}

struct Function {
    body: usize,
    policy: InlinePolicy,
    module: bool,
    calls: Vec<Call>,
}

/// Calls carry the exact declaration spelling selected by the binder. Use both
/// the source owner and runtime name before replacing any owner identities.
#[derive(Default)]
struct Library {
    names: HashMap<String, HashMap<String, DefId>>,
    functions: BTreeMap<DefId, Function>,
}

impl Library {
    fn collect(
        analysis: &WorkingAnalysis,
        world: &World,
        checks: &mut Cancellation<'_>,
    ) -> Result<Self, AnalysisCancelled> {
        let mut library = Self::default();
        for (owner, unit) in &world.folio.units {
            checks.check()?;
            let script = &analysis.units[&unit.id].script;
            if script.inline.is_empty() {
                continue;
            }
            let mut names = HashMap::new();
            for (index, body) in script.bodies.iter().enumerate() {
                checks.check()?;
                let Some(&policy) = script.inline.get(&body.member) else {
                    continue;
                };
                let member = &script.members[body.member.0];
                let Symbol::Member {
                    name,
                    namespace: MemberNamespace::Callable,
                    ..
                } = &member.symbol
                else {
                    continue;
                };
                if !matches!(
                    member.kind,
                    HirMemberKind::Function {
                        event: false,
                        native: false,
                        ..
                    }
                ) {
                    continue;
                }
                let id = DefId {
                    owner: unit.id,
                    member: body.member,
                };
                names.insert(name.clone(), id);
                library.functions.insert(
                    id,
                    Function {
                        body: index,
                        policy,
                        module: unit.module,
                        calls: Vec::new(),
                    },
                );
            }
            library.names.insert(owner.clone(), names);
        }
        // All targets must be indexed before inspecting cross-module calls.
        for (owner, unit) in &world.folio.units {
            for body in &analysis.units[&unit.id].script.bodies {
                checks.check()?;
                let id = DefId {
                    owner: unit.id,
                    member: body.member,
                };
                if library.functions.contains_key(&id) {
                    let calls = library.calls(owner, body, checks)?;
                    library
                        .functions
                        .get_mut(&id)
                        .expect("indexed function")
                        .calls = calls;
                }
            }
        }
        Ok(library)
    }

    fn lookup(&self, owner: &str, name: &str) -> Option<DefId> {
        self.names.get(owner)?.get(name).copied()
    }

    fn helper(&self, owner: &str, name: &str) -> bool {
        self.lookup(owner, name)
            .is_some_and(|id| self.functions[&id].module)
    }

    fn calls(
        &self,
        owner: &str,
        body: &Body,
        checks: &mut Cancellation<'_>,
    ) -> Result<Vec<Call>, AnalysisCancelled> {
        let mut calls = Vec::new();
        let mut seen = HashSet::new();
        for expr in body.nodes.expressions() {
            checks.check()?;
            let ExpressionKind::Call {
                target: Some(call), ..
            } = &expr.kind
            else {
                continue;
            };
            let script = match &call.dispatch {
                Dispatch::Global { script } => script.as_str(),
                Dispatch::Method { receiver }
                    if receiver
                        .is_none_or(|id| body[id].receiver_kind() == ReceiverKind::SelfRef) =>
                {
                    owner
                },
                _ => continue,
            };
            if let Some(target) = self.lookup(script, &call.name)
                && (owner == script || self.functions[&target].module)
                && seen.insert(target)
            {
                calls.push(Call {
                    target,
                    site: expr.span,
                });
            }
        }
        Ok(calls)
    }

    /// Walk every mandatory definition, even if no emitted script reaches its
    /// module. An optional call is a legal stopping point for expansion.
    fn check_cycles(
        &self,
        analysis: &mut WorkingAnalysis,
        checks: &mut Cancellation<'_>,
    ) -> Result<(), AnalysisCancelled> {
        let mut seen = HashSet::new();
        let mut active = HashSet::new();
        for (&id, function) in &self.functions {
            checks.check()?;
            if function.policy != InlinePolicy::Always || !seen.insert(id) {
                continue;
            }
            let mut stack = vec![(id, function.calls.iter())];
            active.insert(id);
            while let Some((caller, edges)) = stack.last_mut() {
                checks.check()?;
                let Some(call) = edges.next() else {
                    active.remove(caller);
                    stack.pop();
                    continue;
                };
                let next = &self.functions[&call.target];
                if next.policy != InlinePolicy::Always {
                    continue;
                }
                if active.contains(&call.target) {
                    let callee =
                        &analysis.units[&call.target.owner].script.members[call.target.member.0];
                    let mut issue = diagnostic(
                        "folio.recursive-inline",
                        "recursive calls cannot all be inline",
                        call.site,
                    );
                    issue.related.push(RelatedLocation {
                        span: callee.span,
                        message: "inline expansion would return to this definition".into(),
                    });
                    analysis
                        .units
                        .get_mut(&caller.owner)
                        .expect("known caller")
                        .diagnostics
                        .push(issue);
                } else if seen.insert(call.target) {
                    active.insert(call.target);
                    stack.push((call.target, next.calls.iter()));
                }
            }
        }
        Ok(())
    }

    fn rebind_symbol(&self, symbol: &mut Symbol, owner: &str) {
        let symbol = match symbol {
            Symbol::Parameter { owner, .. } | Symbol::Local { owner, .. } => owner.as_mut(),
            other => other,
        };
        if let Symbol::Member {
            script,
            name,
            namespace: MemberNamespace::Callable,
        } = symbol
            && self.helper(script, name)
        {
            owner.clone_into(script);
        }
    }

    fn rebind(
        &self,
        body: &mut Body,
        owner: &str,
        checks: &mut Cancellation<'_>,
    ) -> Result<(), AnalysisCancelled> {
        for expr in body.nodes.expressions_mut() {
            checks.check()?;
            if let Some(binding) = &mut expr.binding {
                self.rebind_symbol(&mut binding.symbol, owner);
            }
            if let ExpressionKind::Call {
                target: Some(call), ..
            } = &mut expr.kind
                && let Dispatch::Global { script } = &mut call.dispatch
                && self.helper(script, &call.name)
            {
                owner.clone_into(script);
            }
        }
        for stmt in body.nodes.statements_mut() {
            checks.check()?;
            if let Statement::Variable { declaration, .. } = stmt {
                self.rebind_symbol(&mut declaration.symbol, owner);
            }
        }
        Ok(())
    }
}

pub(in super::super) fn attach_modules(
    analysis: &mut WorkingAnalysis,
    world: &World,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AnalysisCancelled> {
    let mut checks = Cancellation::new(cancelled);
    let library = Library::collect(analysis, world, &mut checks)?;
    library.check_cycles(analysis, &mut checks)?;
    if !library.functions.values().any(|function| function.module) {
        return Ok(());
    }
    for (owner, unit) in &world.folio.units {
        checks.check()?;
        if unit.module {
            continue;
        }
        let mut pending = VecDeque::new();
        let mut attached = HashSet::new();
        let script = &mut analysis
            .units
            .get_mut(&unit.id)
            .expect("known script")
            .script;
        for body in &mut script.bodies {
            let calls = library.calls(owner, body, &mut checks)?;
            if calls
                .iter()
                .any(|call| library.functions[&call.target].module)
            {
                pending.extend(calls);
                library.rebind(body, owner, &mut checks)?;
            }
        }
        // Preserve first-use order. Looking up a module never changes its
        // source script, so siblings and recursive calls can reuse the body.
        while let Some(call) = pending.pop_front() {
            checks.check()?;
            let id = call.target;
            let function = &library.functions[&id];
            if !function.module || !attached.insert(id) {
                continue;
            }
            pending.extend(&function.calls);
            let source = &analysis.units[&id.owner].script;
            let mut member = source.members[id.member.0].clone();
            let mut body = source.bodies[function.body].clone();
            library.rebind_symbol(&mut member.symbol, owner);
            library.rebind(&mut body, owner, &mut checks)?;

            // Append after inheritance is frozen. Helpers never become
            // inherited or participate in a source declaration lookup.
            let script = &mut analysis
                .units
                .get_mut(&unit.id)
                .expect("known script")
                .script;
            body.member = MemberId(script.members.len());
            script.module_helpers.insert(body.member);
            script.inline.insert(body.member, function.policy);
            script.members_mut().push(member);
            script.bodies.push(body);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
