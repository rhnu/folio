//! Source lookup across Reed fragments, imports and selected Papyrus declarations.
use super::{
    Access, Arc, Entry, Import, MemberInfo, Owner, OwnerId, ReservedMember, Scope, ScriptInfo,
    SourceSpan, Symbol, Unit, World, key, owner_symbol,
};

enum ValueSource<'a> {
    Reed(&'a Unit, &'a ReservedMember),
    Papyrus(&'a ScriptInfo, &'a MemberInfo),
}

impl World {
    // Extensions occupy a separate namespace. An alias may select different
    // functions on unrelated receiver types, but there is no overload ranking.
    pub(super) fn extensions<'a>(
        &'a self,
        scope: &'a Scope,
        name: &str,
        receiver: &'a super::Type,
    ) -> impl Iterator<Item = Entry> + 'a {
        scope
            .imports
            .extensions
            .get(name)
            .into_iter()
            .flatten()
            .filter_map(|(owner, member)| self.entry(owner, member, true))
            .filter_map(|entry| self.for_receiver(entry, receiver))
            .filter(|entry| {
                entry.visible(&scope.owner)
                    && entry
                        .extension_receiver()
                        .is_some_and(|ty| super::assignable(self, receiver, ty))
            })
    }

    /// Name operators accept a script or its fragment-local alias, never a
    /// module or an expression that happens to have a script type.
    pub(super) fn runtime_owner(
        &self,
        scope: &Scope,
        qualifier: Option<&str>,
    ) -> Option<&ScriptInfo> {
        let owner = match qualifier {
            None => &scope.owner,
            Some(name) => match scope.imports.ordinary.get(name) {
                Some(Import::Owner(alias)) => alias,
                Some(Import::Member(..)) => return None,
                None => name,
            },
        };
        self.exact_script(owner)
    }

    pub(super) fn state_declaration(
        &self,
        owner: &str,
        name: &str,
    ) -> Option<(&str, Option<SourceSpan>)> {
        super::super::world::lineage(self, owner)
            .find_map(|script| Some((script.name.as_str(), *script.state_names.get(name)?)))
    }

    /// Check disabled modules only after project names and imports have failed.
    pub(super) fn disabled_module(&self, name: &str) -> Option<String> {
        (!self.reed.skse && crate::library::requires_skse(name))
            .then(|| format!("enable skse = true under [languages.reed] to use {name}"))
    }

    /// The user can fix the selected SDK at the call or import. Do not report
    /// an error on the read-only module or treat a misspelling as an API issue.
    pub(super) fn unavailable_helper(&self, owner: &str, name: &str) -> Option<&str> {
        self.reed
            .units
            .get(owner)?
            .names
            .unavailable
            .get(name)
            .map(String::as_str)
    }

    pub(in super::super) fn reed_callable(
        &self,
        owner: &str,
        state: Option<&str>,
        name: &str,
    ) -> Option<&MemberInfo> {
        let member = self.reed.units.get(owner)?.runtime_entry(state, name)?;
        member.callable().then_some(&member.info)
    }

    /// Keep private definitions available for a diagnostic without ever
    /// exposing them through the Papyrus member table.
    pub(in super::super) fn hidden_definition(
        &self,
        owner: &str,
        name: &str,
    ) -> Option<SourceSpan> {
        super::super::world::lineage(self, owner).find_map(|parent| {
            self.reed
                .units
                .get(&parent.name)?
                .names
                .members
                .values()
                .find(|entry| {
                    entry.info.name.eq_ignore_ascii_case(name) && entry.access != Access::Export
                })
                .and_then(|entry| entry.info.definition)
        })
    }

    pub(super) fn exact_script(&self, name: &str) -> Option<&ScriptInfo> {
        self.scripts
            .get(&key(name))
            .filter(|s| s.name == name)
            .map(Arc::as_ref)
    }

    pub(super) fn owner(&self, name: &str) -> Option<Owner> {
        if let Some(unit) = self.reed.units.get(name) {
            Some(Owner {
                symbol: owner_symbol(name, unit.module),
                definition: Some(unit.span),
            })
        } else {
            let info = self.exact_script(name)?;
            Some(Owner {
                symbol: Symbol::Script(info.name.clone()),
                definition: info.definition,
            })
        }
    }

    pub(super) fn value(
        &self,
        scope: &Scope,
        qualifier: Option<&str>,
        name: &str,
    ) -> Option<Entry> {
        self.lookup_value(scope, qualifier, name, &mut |_, _| {})
    }

    fn value_source(&self, owner: &str, name: &str) -> Option<ValueSource<'_>> {
        if let Some(unit) = self.reed.units.get(owner)
            && unit.module
        {
            return Some(ValueSource::Reed(unit, unit.names.declared.get(name)?));
        }
        for ancestor in super::super::world::lineage(self, owner) {
            if let Some(unit) = self.reed.units.get(&ancestor.name) {
                if let Some(member) = unit.names.declared.get(name)
                    && member.access.visible(&ancestor.name, owner)
                {
                    return Some(ValueSource::Reed(unit, member));
                }
            } else if let Some(info) = ancestor
                .members
                .properties
                .get(&key(name))
                .filter(|m| m.name == name)
            {
                return Some(ValueSource::Papyrus(ancestor, info));
            }
        }
        None
    }

    /// Locals and enum variants are handled by the caller. Visible member
    /// values take precedence over both a script name and an owner alias.
    pub(super) fn qualifier<'a>(&self, scope: &'a Scope, name: &'a str) -> Option<&'a str> {
        match self.value_source(&scope.owner, name) {
            Some(ValueSource::Reed(_, member)) if !member.callable => return None,
            Some(ValueSource::Papyrus(..)) => return None,
            _ => {},
        }
        Some(match scope.imports.ordinary.get(name) {
            Some(Import::Owner(alias)) => alias,
            _ => name,
        })
    }

    /// A declaration shadows imports before it has a value. Constant folding
    /// waits on the selected owner and original name, even through an alias.
    pub(super) fn lookup_value(
        &self,
        scope: &Scope,
        qualifier: Option<&str>,
        name: &str,
        pending: &mut dyn FnMut(OwnerId, &str),
    ) -> Option<Entry> {
        let owner = qualifier.unwrap_or(&scope.owner);
        match self.value_source(owner, name) {
            Some(ValueSource::Reed(unit, _)) => {
                let entry = unit.member(name);
                if entry.is_none() {
                    pending(unit.id, name);
                }
                return entry;
            },
            Some(ValueSource::Papyrus(ancestor, info)) => {
                return Some(Entry::papyrus(ancestor, info));
            },
            None => {},
        }
        if qualifier.is_none()
            && let Some(Import::Member(owner, member)) = scope.imports.ordinary.get(name)
        {
            return self.lookup_value(scope, Some(owner), member, pending);
        }
        None
    }

    pub(super) fn entry(&self, owner: &str, name: &str, callable: bool) -> Option<Entry> {
        if let Some(unit) = self.reed.units.get(owner).filter(|unit| unit.module) {
            return unit.member(name);
        }
        for ancestor in super::super::world::lineage(self, owner) {
            if let Some(unit) = self.reed.units.get(&ancestor.name) {
                if let Some(entry) = unit.member(name)
                    && (ancestor.name == owner || entry.access != Access::Private)
                {
                    return Some(entry);
                }
            } else {
                let table = &ancestor.members;
                let found = if callable {
                    table.callables.get(&key(name))
                } else {
                    table.properties.get(&key(name))
                };
                if let Some(info) = found.filter(|m| m.name == name) {
                    return Some(Entry::papyrus(ancestor, info));
                }
            }
        }
        None
    }
}
