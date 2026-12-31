//! Script ancestry is indexed separately from callable members, so script hover
//! never enumerates the SDK's complete member population.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Range,
    sync::{Arc, Mutex},
};

use folio_format_declarations::MemberData;
use folio_hir::{MemberId, MemberKind, MemberNamespace, Symbol, SymbolKey};

use super::IdeSnapshot;

pub(crate) struct HierarchyIndex {
    sources: BTreeSet<String>,
    parents: HashMap<String, String>,
    families: Families,
    callables: Mutex<Callables>,
}

/// Single inheritance makes every script and all its descendants one
/// contiguous interval in preorder. Even a long chain needs only one entry
/// per script, regardless of how many ancestors have been queried.
#[derive(Default)]
struct Families {
    names: Vec<String>,
    ranges: HashMap<String, Family>,
}

struct Family {
    range: Range<usize>,
    // A missing parent has no position. Participants in a cycle share one
    // range, but each has a different position to exclude from its descendants.
    position: Option<usize>,
}

impl Families {
    fn build(
        view: &IdeSnapshot,
        scripts: &HashMap<String, (String, Option<String>)>,
        parents: &HashMap<String, String>,
    ) -> Option<Self> {
        let mut children = HashMap::<&str, Vec<&str>>::new();
        for (child, parent) in parents {
            children.entry(parent).or_default().push(child);
        }
        let mut families = Self::default();
        for key in scripts.keys() {
            if families.ranges.contains_key(key) {
                continue;
            }
            let mut root = key.as_str();
            let mut path = BTreeSet::new();
            while let Some(parent) = parents.get(root) {
                if view.is_cancelled() {
                    return None;
                }
                if !path.insert(root) {
                    break;
                }
                root = parent;
            }
            let mut stack = vec![(root, false)];
            while let Some((key, exiting)) = stack.pop() {
                if view.is_cancelled() {
                    return None;
                }
                let offset = families.names.len();
                if exiting {
                    families.ranges.get_mut(key)?.range.end = offset;
                } else if !families.ranges.contains_key(key) {
                    let position = scripts.get(key).map(|(name, _)| {
                        families.names.push(name.clone());
                        offset
                    });
                    families.ranges.insert(
                        key.to_owned(),
                        Family {
                            range: offset..offset,
                            position,
                        },
                    );
                    stack.push((key, true));
                    if let Some(items) = children.get(key) {
                        stack.extend(items.iter().map(|&child| (child, false)));
                    }
                }
            }
            // An incomplete edit can introduce a cycle. Every participant
            // reaches the same set of scripts, including branches off the cycle.
            if path.contains(root) {
                let range = families.ranges.get(root)?.range.clone();
                let mut current = parents.get(root)?;
                while current != root {
                    families.ranges.get_mut(current)?.range = range.clone();
                    current = parents.get(current)?;
                }
            }
        }
        Some(families)
    }

    fn get(&self, owner: &str) -> Option<&Family> { self.ranges.get(&owner.to_ascii_lowercase()) }

    /// Counts and navigation use the same two slices without walking the tree.
    fn descendants(&self, owner: &str) -> [&[String]; 2] {
        let Some(family) = self.get(owner) else {
            return [&[], &[]];
        };
        match family.position {
            Some(id) => [
                &self.names[family.range.start..id],
                &self.names[id + 1..family.range.end],
            ],
            None => [&self.names[family.range.clone()], &[]],
        }
    }
}

/// Only inspect members of requested families. Each callable is stored at its
/// declaring script's preorder position, shared by every ancestor query.
struct Callables {
    pending: BTreeSet<usize>,
    by_name: BTreeMap<(String, usize), Vec<Symbol>>,
}

impl Callables {
    fn add_script(&mut self, view: &IdeSnapshot, id: usize, owner: &str) -> Option<()> {
        // Repeated declarations in a broken edit still represent one target.
        let mut entries = HashMap::new();
        let mut add = |symbol: Symbol| {
            entries.entry(SymbolKey::new(&symbol)).or_insert(symbol);
        };
        if let Some(script) = view.analysis.script(owner) {
            for (i, member) in script.members.iter().enumerate() {
                if i.is_multiple_of(128) && view.is_cancelled() {
                    return None;
                }
                if let MemberKind::Function { global: false, .. } = member.kind
                    && matches!(
                        member.symbol,
                        Symbol::Member { .. } | Symbol::StateMember { .. }
                    )
                    && !script.module_helpers.contains(&MemberId(i))
                {
                    add(member.symbol.clone());
                }
            }
        } else if let Some(script) = view.analysis.external_script(owner) {
            let members = script.members.iter().map(|item| (None, item)).chain(
                script.states.iter().flat_map(|state| {
                    state
                        .members
                        .iter()
                        .map(move |item| (Some(&state.name), item))
                }),
            );
            for (i, (state, member)) in members.enumerate() {
                if i.is_multiple_of(128) && view.is_cancelled() {
                    return None;
                }
                if !matches!(
                    member.data,
                    MemberData::Function { global: false, .. } | MemberData::Event { .. }
                ) {
                    continue;
                }
                let symbol = if let Some(state) = state {
                    Symbol::StateMember {
                        script: script.name.clone(),
                        state: state.clone(),
                        name: member.name.clone(),
                    }
                } else {
                    Symbol::Member {
                        namespace: MemberNamespace::Callable,
                        script: script.name.clone(),
                        name: member.name.clone(),
                    }
                };
                add(symbol);
            }
        }
        for symbol in entries.into_values() {
            let key = (crate::navigation::name(&symbol).to_ascii_lowercase(), id);
            self.by_name.entry(key).or_default().push(symbol);
        }
        self.pending.remove(&id);
        Some(())
    }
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
        let parents = scripts
            .iter()
            .filter_map(|(key, (_, parent))| {
                Some((key.clone(), parent.as_ref()?.to_ascii_lowercase()))
            })
            .collect();
        let families = Families::build(view, &scripts, &parents)?;
        tracing::debug!(
            scripts = families.names.len(),
            "editor ancestry index ready"
        );
        Some(Self {
            sources,
            parents,
            callables: Mutex::new(Callables {
                pending: (0..families.names.len()).collect(),
                by_name: BTreeMap::new(),
            }),
            families,
        })
    }

    pub(crate) fn derives(&self, child: &str, ancestor: &str) -> bool {
        if child.eq_ignore_ascii_case(ancestor) {
            return false;
        }
        self.families
            .get(child)
            .and_then(|family| family.position)
            .is_some_and(|id| {
                self.families
                    .get(ancestor)
                    .is_some_and(|family| family.range.contains(&id))
            })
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
        for child in self.families.descendants(owner).into_iter().flatten() {
            if view.is_cancelled() {
                return None;
            }
            relatives.insert(child.to_ascii_lowercase());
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

    /// A count needs neither cloned symbols nor presentation order. Use exactly
    /// the same selected families and compatible overrides for navigation.
    fn query(
        &self,
        view: &IdeSnapshot,
        target: &Symbol,
        mut output: Option<&mut Vec<Symbol>>,
    ) -> Option<usize> {
        if view.is_cancelled() {
            return None;
        }
        let (owner, name) = match target {
            Symbol::Script(name) | Symbol::SelfReceiver { script: name } => {
                let descendants = self.families.descendants(name);
                let count = descendants[0].len() + descendants[1].len();
                if let Some(result) = output {
                    result.reserve(count);
                    for child in descendants.into_iter().flatten() {
                        if view.is_cancelled() {
                            return None;
                        }
                        result.push(Symbol::Script(child.clone()));
                    }
                }
                return Some(count);
            },
            Symbol::Member {
                namespace: MemberNamespace::Callable,
                script,
                name,
            }
            | Symbol::StateMember { script, name, .. } => (script, name),
            _ => return Some(0),
        };
        if !view.analysis.is_instance_callable(target) {
            return Some(0);
        }
        let family = self.families.get(owner)?;
        let range = &family.range;
        let name = name.to_ascii_lowercase();
        // Publish a complete script at a time. Cancellation retains finished
        // scripts, and leaves the interrupted one pending for the next request.
        loop {
            if view.is_cancelled() {
                return None;
            }
            let mut index = self.callables.lock().expect("callable index lock");
            if let Some(id) = index.pending.range(range.clone()).next().copied() {
                index.add_script(view, id, &self.families.names[id])?;
                continue;
            }
            let keys = (name.clone(), range.start)..(name, range.end);
            let mut count = 0;
            for ((_, id), members) in index.by_name.range(keys) {
                for item in members {
                    if view.is_cancelled() {
                        return None;
                    }
                    if family.position == Some(*id) && crate::navigation::same(target, item) {
                        continue;
                    }
                    if view.analysis.compatible_implementation(target, item) {
                        count += 1;
                        if let Some(result) = output.as_mut() {
                            result.push(item.clone());
                        }
                    }
                }
            }
            return Some(count);
        }
    }

    pub(crate) fn implementations(
        &self,
        view: &IdeSnapshot,
        target: &Symbol,
    ) -> Option<Vec<Symbol>> {
        let mut result = Vec::new();
        self.query(view, target, Some(&mut result))?;
        result.sort_by_cached_key(|symbol| format!("{symbol:?}").to_ascii_lowercase());
        if view.is_cancelled() {
            return None;
        }
        tracing::debug!(symbol = ?target, implementations = result.len(), "editor implementations indexed");
        Some(result)
    }
}

impl IdeSnapshot {
    /// Count selected implementations when both source and generated
    /// declarations can be shown by the client.
    pub fn implementation_count(&self, symbol: &Symbol) -> usize {
        self.hierarchy()
            .and_then(|index| index.query(self, symbol, None))
            .unwrap_or(0)
    }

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
            | Symbol::StateMember { .. } => self.analysis.is_instance_callable(symbol),
            _ => false,
        }
    }
}
