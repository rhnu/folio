//! A cleanup sees the bindings in scope at registration, but their values at
//! exit. Its writes belong to outgoing edges, never to the following statement.
use super::{Binder, Flow, HashSet, Statement, Symbol, Type, ast};

pub(super) struct Write {
    symbol: Symbol,
    definite: bool,
}

impl Write {
    pub(super) fn apply(&self, flow: &mut Flow) {
        flow.present.remove(&self.symbol);
        if self.definite {
            flow.initialized.insert(self.symbol.clone());
        }
    }
}

impl Binder<'_> {
    pub(super) fn defer(&mut self, block: &ast::Block) -> Statement {
        let before = self.flow.clone();
        // A mutable value may change between registration and any exit.
        self.forget_mutable_presence();
        let outer_loop = self.loop_exit.take();
        let outer_writes = self.deferred_writes.replace(HashSet::new());
        let body = self.block(block);
        self.loop_exit = outer_loop;
        let writes = std::mem::replace(&mut self.deferred_writes, outer_writes)
            .expect("checking a deferred block");
        let after = std::mem::replace(&mut self.flow, before);
        for local in self.locals.values().filter(|local| local.mutable) {
            let symbol = &local.declaration.symbol;
            if writes.contains(symbol) {
                self.pending.push(Write {
                    symbol: symbol.clone(),
                    definite: after.initialized.contains(symbol),
                });
                if let Some(outer) = &mut self.deferred_writes {
                    outer.insert(symbol.clone());
                }
            }
        }
        if !matches!(self.ty(body), Type::Void | Type::Error | Type::Never) {
            self.facts.error(
                self.at(block.range),
                "reed.defer-value",
                "a deferred block cannot yield a value. Discard the result with a semicolon",
            );
        }
        Statement::Defer(body)
    }

    pub(super) fn finish_scope(&mut self, start: usize) {
        for write in self.pending.drain(start..).rev() {
            write.apply(&mut self.flow);
        }
    }
}
