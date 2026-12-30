//! Script ancestry is indexed separately from callable members, so script hover
//! never enumerates the SDK's complete member population.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
};

use folio_format_declarations::MemberData;
use folio_hir::{MemberKind, MemberNamespace, Symbol, SymbolKey};

use super::IdeSnapshot;

pub(crate) struct HierarchyIndex {
    sources: BTreeSet<String>,
    parents: HashMap<String, String>,
    children: HashMap<String, Vec<Symbol>>,
    implementations: Mutex<HashMap<SymbolKey, Arc<Vec<Symbol>>>>,
}

impl HierarchyIndex {
    pub(crate) fn build(view: &IdeSnapshot) -> Option<Self> {
        let mut scripts = HashMap::<String, (String, Option<String>)>::new();
        let mut sources = BTreeSet::new();
        for file in view.analysis.file_ids() {
            if view.is_cancelled() {
                return None;
            }
            for script in view.analysis.owners_in_file(file) {
                let Some(name) = script.name.as_ref().filter(|name| name.span.file == file) else {
                    continue;
                };
                if !view
                    .analysis
                    .script(&name.text)
                    .is_some_and(|root| Arc::ptr_eq(&root, &script))
                {
                    continue;
                }
                sources.insert(name.text.to_ascii_lowercase());
                scripts.entry(name.text.to_ascii_lowercase()).or_insert((
                    name.text.clone(),
                    script.parent.as_ref().map(|item| item.text.clone()),
                ));
            }
        }
        for script in view
            .analysis
            .external_declarations()
            .iter()
            .flat_map(|bundle| &bundle.scripts)
        {
            if view.is_cancelled() {
                return None;
            }
            let key = script.name.to_ascii_lowercase();
            if scripts.contains_key(&key) {
                continue;
            }
            let selected = view.analysis.external_script(&script.name)?;
            scripts.insert(key, (selected.name.clone(), selected.parent.clone()));
        }
        let mut parents = HashMap::new();
        let mut children = HashMap::<String, Vec<Symbol>>::new();
        for (key, (name, parent)) in scripts {
            if let Some(parent) = parent {
                let parent = parent.to_ascii_lowercase();
                parents.insert(key, parent.clone());
                children
                    .entry(parent)
                    .or_default()
                    .push(Symbol::Script(name));
            }
        }
        tracing::debug!(scripts = parents.len(), "editor ancestry index ready");
        Some(Self {
            sources,
            parents,
            children,
            implementations: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn derives(&self, child: &str, ancestor: &str) -> bool {
        let ancestor = ancestor.to_ascii_lowercase();
        let mut current = self.parents.get(&child.to_ascii_lowercase());
        let mut seen = BTreeSet::new();
        while let Some(name) = current {
            if *name == ancestor {
                return true;
            }
            if !seen.insert(name) {
                break;
            }
            current = self.parents.get(name);
        }
        false
    }

    fn descendants(&self, view: &IdeSnapshot, ancestor: &str) -> Option<Vec<Symbol>> {
        let mut pending = vec![ancestor.to_ascii_lowercase()];
        let mut seen = BTreeSet::new();
        let mut result = Vec::new();
        while let Some(name) = pending.pop() {
            if view.is_cancelled() {
                return None;
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(children) = self.children.get(&name) {
                for child in children {
                    if let Symbol::Script(name) = child {
                        pending.push(name.to_ascii_lowercase());
                    }
                    result.push(child.clone());
                }
            }
        }
        Some(result)
    }

    /// Also consider incompatible signatures. Renaming into an existing dispatch
    /// family could change which body handles an already compiled external call.
    pub(crate) fn external_conflict(
        &self,
        view: &IdeSnapshot,
        owner: &str,
        namespace: MemberNamespace,
        name: &str,
    ) -> Option<bool> {
        let mut relatives = BTreeSet::new();
        let mut current = self.parents.get(&owner.to_ascii_lowercase());
        while let Some(parent) = current {
            if !relatives.insert(parent.clone()) {
                break;
            }
            current = self.parents.get(parent);
        }
        for child in self.descendants(view, owner)? {
            if let Symbol::Script(script) = child {
                relatives.insert(script.to_ascii_lowercase());
            }
        }
        for key in relatives {
            if view.is_cancelled() {
                return None;
            }
            if self.sources.contains(&key) {
                continue;
            }
            let script = view.analysis.external_script(&key)?;
            if script
                .members
                .iter()
                .chain(script.states.iter().flat_map(|state| &state.members))
                .any(|member| {
                    member.kind().namespace() == namespace && member.name.eq_ignore_ascii_case(name)
                })
            {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Find compatible overrides in selected source and external descendant scripts.
    fn member_implementations(
        &self,
        view: &IdeSnapshot,
        target: &Symbol,
        owner: &str,
        name: &str,
    ) -> Option<Vec<Symbol>> {
        let Some(kind @ (_, false)) = callable_kind(view, target) else {
            return Some(Vec::new());
        };
        let mut eligible = self
            .descendants(view, owner)?
            .into_iter()
            .filter_map(|symbol| {
                if let Symbol::Script(name) = symbol {
                    Some(name.to_ascii_lowercase())
                } else {
                    None
                }
            })
            .collect::<BTreeSet<_>>();
        eligible.insert(owner.to_ascii_lowercase());
        let mut candidates = Vec::new();
        for child in &eligible {
            if view.is_cancelled() {
                return None;
            }
            if let Some(script) = view.analysis.script(child) {
                candidates.extend(
                    script
                        .members
                        .iter()
                        .filter(|item| {
                            matches!(
                                item.symbol,
                                Symbol::Member {
                                    namespace: MemberNamespace::Callable,
                                    ..
                                } | Symbol::StateMember { .. }
                            ) && crate::navigation::name(&item.symbol).eq_ignore_ascii_case(name)
                        })
                        .map(|item| item.symbol.clone()),
                );
                continue;
            }
            let Some(script) = view.analysis.external_script(child) else {
                continue;
            };
            candidates.extend(
                script
                    .members
                    .iter()
                    .filter(|item| {
                        item.kind().namespace() == MemberNamespace::Callable
                            && item.name.eq_ignore_ascii_case(name)
                    })
                    .map(|item| Symbol::Member {
                        namespace: MemberNamespace::Callable,
                        script: script.name.clone(),
                        name: item.name.clone(),
                    }),
            );
            for state in &script.states {
                if view.is_cancelled() {
                    return None;
                }
                candidates.extend(
                    state
                        .members
                        .iter()
                        .filter(|item| item.name.eq_ignore_ascii_case(name))
                        .map(|item| Symbol::StateMember {
                            script: script.name.clone(),
                            state: state.name.clone(),
                            name: item.name.clone(),
                        }),
                );
            }
        }
        candidates.retain(|candidate| {
            !crate::navigation::same(target, candidate)
                && callable_kind(view, candidate) == Some(kind)
        });
        Some(candidates)
    }

    pub(crate) fn implementations(
        &self,
        view: &IdeSnapshot,
        target: &Symbol,
    ) -> Option<Arc<Vec<Symbol>>> {
        let key = SymbolKey::new(target);
        if let Some(cached) = self
            .implementations
            .lock()
            .expect("validated semantic index")
            .get(&key)
        {
            return Some(Arc::clone(cached));
        }
        if view.is_cancelled() {
            return None;
        }
        let mut result = match target {
            Symbol::Script(name) | Symbol::SelfReceiver { script: name } => {
                self.descendants(view, name)?
            },
            Symbol::Member {
                namespace: MemberNamespace::Callable,
                script: owner,
                name,
            }
            | Symbol::StateMember {
                script: owner,
                name,
                ..
            } => self.member_implementations(view, target, owner, name)?,
            _ => Vec::new(),
        };
        result.sort_by_key(|symbol| format!("{symbol:?}").to_ascii_lowercase());
        result.dedup_by(|a, b| crate::navigation::same(a, b));
        if view.is_cancelled() {
            return None;
        }
        tracing::debug!(symbol = ?target, implementations = result.len(), "editor implementations indexed");
        let result = Arc::new(result);
        let mut cache = self
            .implementations
            .lock()
            .expect("validated semantic index");
        Some(Arc::clone(cache.entry(key).or_insert(result)))
    }
}

impl IdeSnapshot {
    /// Decide whether to offer navigation without enumerating descendants.
    pub fn can_have_implementations(&self, symbol: &Symbol) -> bool {
        match symbol {
            Symbol::Script(name) | Symbol::SelfReceiver { script: name } => {
                self.analysis.script(name).is_some()
                    || self.analysis.external_script(name).is_some()
            },
            Symbol::Member {
                namespace: MemberNamespace::Callable,
                ..
            }
            | Symbol::StateMember { .. } => {
                matches!(callable_kind(self, symbol), Some((_, false)))
            },
            _ => false,
        }
    }
}

fn callable_kind(view: &IdeSnapshot, symbol: &Symbol) -> Option<(bool, bool)> {
    for definition in view.definitions(symbol)? {
        if let Some(id) = view.analysis.definition_id(*definition)
            && let Some(member) = view.analysis.member(id)
        {
            return match member.kind {
                MemberKind::Function { event, global, .. } => Some((event, global)),
                _ => None,
            };
        }
    }
    match crate::presentation::external_member(view, symbol)?.data {
        MemberData::Function { global, .. } => Some((false, global)),
        MemberData::Event { .. } => Some((true, false)),
        _ => None,
    }
}
