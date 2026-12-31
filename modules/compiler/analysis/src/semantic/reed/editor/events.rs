//! The compiler supplies candidate contracts. The editor chooses source layout.
use std::collections::{BTreeMap, HashSet};

use folio_source::SourceSpan;

use super::{
    AnalysisCancelled, AnalysisView, Entry, FileId, MemberKind, Symbol, Type, ast, checkpoint, key,
    lineage,
};
use crate::ReedEvent;

fn event_signature(name: &str, entry: &Entry) -> ReedEvent {
    ReedEvent {
        name: name.into(),
        parameters: entry
            .info
            .parameters
            .iter()
            .map(|(name, ty, _)| (name.clone(), ty.clone()))
            .collect(),
    }
}

impl AnalysisView {
    /// Only a missing, unqualified name on this exact receiver is safe to
    /// introduce in the current fragment. Never edit a dependency or guess a type.
    pub fn missing_reed_callback(&self, at: SourceSpan) -> Option<ReedEvent> {
        let world = &self.semantic().world;
        let site = world.reed.facts.registration(at.file, at.range.start)?;
        if site.callback != at || !world.reed.skse {
            return None;
        }
        let parse = self.reed_parse(at.file)?;
        let fragment = parse
            .fragments
            .iter()
            .find(|part| part.range.start <= at.range.start && at.range.end <= part.range.end)?;
        if site.receiver != fragment.name.text
            || fragment.kind == ast::FragmentKind::Module
            || !matches!(
                parse.name_argument(at.range.start),
                Some((ast::NameOperator::Callback, None))
            )
        {
            return None;
        }
        let name = self.text(at.file)?.get(at.range.start..at.range.end)?;
        let owner = world.exact_script(&site.receiver)?;
        if !ast::is_identifier(name)
            || !owner.dialect.is_identifier(name)
            || key(name).starts_with("__reed_")
            || matches!(key(name).as_str(), "oninit" | "onbeginstate" | "onendstate")
            || world.entry(&site.receiver, name, true).is_some()
            || lineage(world, &site.receiver).any(|s| s.members.callables.contains_key(&key(name)))
        {
            return None;
        }
        let Some(Symbol::ModEvent {
            script,
            name: event,
        }) = &site.event
        else {
            return None;
        };
        let contract = world.reed.units.get(script)?.names.members.get(event)?;
        let mut seen = HashSet::new();
        for (parameter, ty, default) in &contract.info.parameters {
            if parameter == "_"
                || !ast::is_identifier(parameter)
                || !owner.dialect.is_identifier(parameter)
                || key(parameter).starts_with("__reed_")
                || !seen.insert(key(parameter))
                || matches!(
                    ty,
                    Type::Error | Type::Script(_) | Type::Array(_) | Type::Enum { .. }
                )
                || !matches!(default, folio_hir::ParameterDefault::Required)
            {
                return None;
            }
        }
        Some(event_signature(name, contract))
    }

    /// A partially written state header may already have a declaration, so use
    /// the same empty-state or inherited contract as the binder.
    pub fn reed_state_parameter(
        &self,
        file: FileId,
        byte: usize,
        state: &str,
        event: &str,
        slot: usize,
    ) -> Option<(String, Type)> {
        let script = self.script_at(file, byte)?;
        let owner = &script.name.as_ref()?.text;
        let world = &self.semantic().world;
        world.reed.units.get(owner).filter(|unit| !unit.module)?;
        let contract = world.callable_contract(owner, event, Some(state))?;
        if contract.info.kind != MemberKind::Event || contract.info.global {
            return None;
        }
        let (name, ty, _) = contract.info.parameters.get(slot)?;
        Some((name.clone(), ty.clone()))
    }

    /// Collect empty-state events still available to a named state, including
    /// implementations inherited from the selected Papyrus declarations.
    ///
    /// # Errors
    /// Returns cancellation when the project view is superseded.
    pub fn reed_state_events(
        &self,
        file: FileId,
        byte: usize,
        state: &str,
        prefix: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<ReedEvent>, AnalysisCancelled> {
        let Some(script) = self.script_at(file, byte) else {
            return Ok(Vec::new());
        };
        let Some(owner) = script.name.as_ref().map(|n| n.text.as_str()) else {
            return Ok(Vec::new());
        };
        let world = &self.semantic().world;
        let Some(unit) = world.reed.units.get(owner).filter(|unit| !unit.module) else {
            return Ok(Vec::new());
        };
        let mut candidates = BTreeMap::new();
        let mut collect = |name: &str| {
            if !name.starts_with(prefix)
                || !ast::is_identifier(name)
                || unit.declaration(Some(state), name).is_some()
                || candidates.contains_key(name)
            {
                return;
            }
            if let Some(contract) = world.callable_contract(owner, name, Some(state))
                && contract.info.kind == MemberKind::Event
                && !contract.info.global
            {
                candidates.insert(name.to_owned(), event_signature(name, &contract));
            } else if matches!(name, "OnBeginState" | "OnEndState") {
                candidates.insert(
                    name.to_owned(),
                    ReedEvent {
                        name: name.to_owned(),
                        parameters: Vec::new(),
                    },
                );
            }
        };
        for script in lineage(world, owner) {
            checkpoint(cancelled)?;
            for member in script
                .members
                .callables
                .values()
                .filter(|m| m.kind == MemberKind::Event)
            {
                checkpoint(cancelled)?;
                collect(&member.name);
            }
        }
        collect("OnBeginState");
        collect("OnEndState");
        Ok(candidates.into_values().collect())
    }
}
