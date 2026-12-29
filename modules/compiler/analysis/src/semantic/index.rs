//! The identity of a compilation unit is its main declaration. File offsets are
//! only used to select the appropriate part of the unit for an editor query.
use folio_hir::{DefId, MemberId, OwnerId, Script};
use folio_source::{FileId, SourceSpan, TextRange};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Fragment {
    pub owner: OwnerId,
    pub range: TextRange,
}

#[derive(Default)]
pub(crate) struct DefinitionIndex {
    /// This is the runtime script namespace. Module names never enter it.
    pub scripts: BTreeMap<String, OwnerId>,
    pub parts: BTreeMap<FileId, Vec<Fragment>>,
    pub sources: BTreeMap<OwnerId, BTreeSet<FileId>>,
    definitions: std::collections::HashMap<SourceSpan, DefId>,
    bodies: BTreeMap<DefId, usize>,
}

impl DefinitionIndex {
    pub fn link(&mut self, owner: OwnerId, part: SourceSpan) {
        self.parts.entry(part.file).or_default().push(Fragment {
            owner,
            range: part.range,
        });
        self.sources.entry(owner).or_default().insert(part.file);
    }

    pub fn register(&mut self, owner: OwnerId, script: &Script) {
        for (ordinal, member) in script.members.iter().enumerate() {
            let id = DefId {
                owner,
                member: MemberId(ordinal),
            };
            if !script.module_helpers.contains(&id.member) {
                // A synthesized getter can share the property's name span.
                self.definitions.entry(member.span).or_insert(id);
            }
        }
        for (position, body) in script.bodies.iter().enumerate() {
            self.bodies.insert(
                DefId {
                    owner,
                    member: body.member,
                },
                position,
            );
        }
    }

    pub fn definition(&self, span: SourceSpan) -> Option<DefId> {
        self.definitions.get(&span).copied()
    }

    pub fn body(&self, def: DefId) -> Option<usize> {
        self.bodies.get(&def).copied()
    }

    pub fn at(&self, file: FileId, byte: usize) -> Option<OwnerId> {
        let parts = self.parts.get(&file)?;
        parts
            .iter()
            .find(|part| part.range.start <= byte && byte < part.range.end)
            .or_else(|| parts.iter().find(|part| part.range.end == byte))
            .map(|part| part.owner)
    }

    pub fn single(&self, file: FileId) -> Option<OwnerId> {
        let parts = self.parts.get(&file)?;
        let first = parts.first()?.owner;
        parts
            .iter()
            .all(|part| part.owner == first)
            .then_some(first)
    }
}
