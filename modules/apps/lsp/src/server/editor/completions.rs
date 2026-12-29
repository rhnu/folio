//! A bounded session cache resolves the selected candidate without rebuilding its list.
use std::collections::VecDeque;

use super::{Arc, FileId, Mutex};

#[derive(Clone, Default)]
pub(in crate::server) struct CompletionCache(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    next: u64,
    lists: VecDeque<CompletionList>,
}

struct CompletionList {
    id: u64,
    generation: u64,
    file: FileId,
    items: Arc<Vec<folio_ide::CompletionItem>>,
}

impl CompletionCache {
    pub fn clear(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.lists.clear();
        }
    }

    pub fn insert(
        &self,
        generation: u64,
        file: FileId,
        items: Arc<Vec<folio_ide::CompletionItem>>,
    ) -> u64 {
        let mut state = self.0.lock().expect("completion cache");
        state.next += 1;
        let id = state.next;
        state.lists.push_back(CompletionList {
            id,
            generation,
            file,
            items,
        });
        while state.lists.len() > 8 {
            state.lists.pop_front();
        }
        id
    }

    /// Retain one source identity per list instead of repeating its URI in every candidate.
    pub fn file(&self, id: u64, generation: u64) -> Option<FileId> {
        let state = self.0.lock().ok()?;
        Some(state.list(id, generation)?.file)
    }

    pub fn get(&self, id: u64, generation: u64, index: usize) -> Option<folio_ide::CompletionItem> {
        let state = self.0.lock().ok()?;
        state.list(id, generation)?.items.get(index).cloned()
    }
}

impl State {
    fn list(&self, id: u64, generation: u64) -> Option<&CompletionList> {
        self.lists
            .iter()
            .find(|list| list.id == id && list.generation == generation)
    }
}

#[cfg(test)]
mod tests;
