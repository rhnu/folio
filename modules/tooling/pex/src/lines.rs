//! Match debug mappings by full physical identity, without guessing from line counts.
use std::collections::{HashMap, HashSet};

use folio_format_pex::{PexFile, PexMemberId, PexMemberKind};

/// Never attach an orphan, a duplicate record or an inconsistent map to a
/// particular body. The Folio preamble stores those rows independently.
pub(crate) fn debug_slots(file: &PexFile) -> HashMap<PexMemberId, usize> {
    let mut by_name = HashMap::new();
    let mut result = HashMap::new();
    for id in file.member_ids() {
        let obj = &file.objects[id.object];
        let Some(owner) = file.resolve_string(obj.name) else {
            continue;
        };
        let Some(state) = (match id.kind {
            PexMemberKind::State { state, .. } => file.resolve_string(obj.states[state].name),
            _ => Some(""),
        }) else {
            continue;
        };
        let Some(name) = file.function(id).and_then(|f| file.resolve_string(f.name)) else {
            continue;
        };
        by_name
            .entry((owner, state, name, id.kind.debug_type()))
            .and_modify(|previous| *previous = None)
            .or_insert(Some(id));
    }
    let mut seen = HashSet::new();
    if let Some(debug) = &file.debug_info {
        for (i, row) in debug.functions.iter().enumerate() {
            let Some(owner) = file.resolve_string(row.object_name) else {
                continue;
            };
            let Some(state) = file.resolve_string(row.state_name) else {
                continue;
            };
            let Some(name) = file.resolve_string(row.function_name) else {
                continue;
            };
            let Some(&Some(id)) = by_name.get(&(owner, state, name, row.function_type)) else {
                continue;
            };
            if !seen.insert(id) {
                result.remove(&id);
            } else if !row.instruction_line_map.is_empty()
                && file
                    .function(id)
                    .is_some_and(|f| f.instructions.len() == row.instruction_line_map.len())
            {
                result.insert(id, i);
            }
        }
    }
    result
}
