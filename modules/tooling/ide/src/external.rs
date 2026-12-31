//! Pure navigation and hover over supplied PSC snapshots and generated declarations.

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

use folio_hir::{MemberNamespace, Symbol, SymbolKey};
use folio_papyrus::{PapyrusDialect, Parse, SyntaxKind, SyntaxNode, SyntaxToken, parse};
use folio_source::{LineIndex, TextRange};

use crate::{Hover, IdeSnapshot, PositionIndex, language_help, symbols::declaration_name};

/// Resolve the selected provider for a script, member or named argument.
pub fn symbol_script(symbol: &Symbol) -> Option<&str> {
    match symbol {
        Symbol::Script(script)
        | Symbol::SelfReceiver { script }
        | Symbol::ParentReceiver { script }
        | Symbol::Member { script, .. }
        | Symbol::State { script, .. }
        | Symbol::StateMember { script, .. } => Some(script),
        Symbol::Parameter { owner, .. } => symbol_script(owner),
        _ => None,
    }
}

/// One selected PSC buffer or generated API body. Protocol-specific provenance
/// precedes this body only in the editor and never changes its byte offsets.
#[derive(Debug)]
pub struct DeclarationDocument {
    text: Arc<str>,
    pub(crate) declarations: Vec<(Symbol, TextRange)>,
    ranges: HashMap<SymbolKey, Option<TextRange>>,
    lines: Arc<LineIndex>,
    dialect: PapyrusDialect,
    parsed: OnceLock<Parse>,
}

impl DeclarationDocument {
    /// Both constructors supply nonoverlapping identifier ranges in source order.
    pub(crate) fn new(
        text: Arc<str>,
        declarations: Vec<(Symbol, TextRange)>,
        dialect: PapyrusDialect,
    ) -> Self {
        let mut ranges = HashMap::with_capacity(declarations.len());
        for (symbol, range) in &declarations {
            // A duplicated declaration in an edited dependency has no unique target.
            ranges
                .entry(SymbolKey::new(symbol))
                .and_modify(|value| *value = None)
                .or_insert(Some(*range));
        }
        let lines = Arc::new(LineIndex::from_arc(Arc::clone(&text)));
        Self {
            text,
            declarations,
            ranges,
            lines,
            dialect,
            parsed: OnceLock::new(),
        }
    }

    pub fn text(&self) -> &str { &self.text }

    pub fn positions(&self) -> PositionIndex<'_> {
        PositionIndex {
            text: &self.text,
            lines: Arc::clone(&self.lines),
        }
    }

    pub fn span(&self, symbol: &Symbol) -> Option<TextRange> {
        let key = match symbol {
            Symbol::ParentReceiver { script } => SymbolKey::new(&Symbol::Script(script.clone())),
            _ => SymbolKey::new(symbol),
        };
        self.ranges.get(&key).copied().flatten()
    }

    pub fn symbol_at(&self, byte: usize) -> Option<Symbol> {
        if let Some((symbol, _)) = self.declaration_at(byte) {
            return Some(symbol.clone());
        }
        self.script_reference(&self.token_at(byte)?)
    }

    /// Exact name spans include PEX callables rendered inside comments. Only
    /// language help and script references need a syntax tree for generated APIs.
    pub fn hover(&self, view: &IdeSnapshot, byte: usize) -> Option<(Hover, TextRange)> {
        if let Some((symbol, range)) = self.declaration_at(byte)
            && let Some(item) = crate::hover_symbol(view, symbol)
        {
            return Some((item, range));
        }
        let token = self.token_at(byte)?;
        if let Some(symbol) = self.script_reference(&token)
            && let Some(item) = crate::hover_symbol(view, &symbol)
        {
            return Some((item, crate::symbols::token_range(&token)));
        }
        language_help::at(&token, self.dialect)
    }

    fn token_at(&self, byte: usize) -> Option<SyntaxToken> {
        if !self.text.is_char_boundary(byte) {
            return None;
        }
        let parsed = self.parsed.get_or_init(|| parse(&self.text, self.dialect));
        language_help::token_at(&parsed.syntax(), byte)
    }

    fn declaration_at(&self, byte: usize) -> Option<(&Symbol, TextRange)> {
        let index = self
            .declarations
            .partition_point(|(_, range)| range.end <= byte);
        let (symbol, range) = self.declarations.get(index)?;
        (range.start <= byte && self.span(symbol).is_some()).then_some((symbol, *range))
    }

    fn script_reference(&self, token: &SyntaxToken) -> Option<Symbol> {
        if token.kind() != SyntaxKind::Ident || !self.dialect.is_identifier(token.text()) {
            return None;
        }
        let parent = token.parent()?;
        let reference = match parent.kind() {
            SyntaxKind::TypeRef | SyntaxKind::ImportDecl => true,
            // A flag like Hidden can also be a valid script name.
            SyntaxKind::ScriptDecl => declaration_name(&parent, "extends")
                .is_some_and(|(_, range)| range == crate::symbols::token_range(token)),
            _ => false,
        };
        reference.then(|| Symbol::Script(token.text().into()))
    }
}

pub(crate) fn psc_document(
    selected: &str,
    text: Arc<str>,
    dialect: PapyrusDialect,
) -> DeclarationDocument {
    let parsed = parse(&text, dialect);
    let root = parsed.syntax();
    let mut names = Vec::new();
    if let Some(script) = root
        .children()
        .find(|node| node.kind() == SyntaxKind::ScriptDecl)
        && let Some((owner, range)) = declaration_name(&script, "scriptname")
        && owner.eq_ignore_ascii_case(selected)
        && dialect.is_identifier(&owner)
    {
        names.push((Symbol::Script(owner.clone()), range));
        for node in exported_nodes(&root) {
            let Some((member, span)) = exported_member(&node, &owner) else {
                continue;
            };
            // Error recovery can consume a keyword in an identifier position.
            if !dialect.is_identifier(&text[span.start..span.end]) {
                continue;
            }
            for parameter in node
                .children()
                .filter(|n| n.kind() == SyntaxKind::ParameterList)
                .flat_map(|list| list.children())
                .filter(|n| n.kind() == SyntaxKind::Parameter)
            {
                if let Some((name, range)) = declaration_name(&parameter, "")
                    && dialect.is_identifier(&name)
                {
                    names.push((
                        Symbol::Parameter {
                            owner: Box::new(member.clone()),
                            name,
                        },
                        range,
                    ));
                }
            }
            names.push((member, span));
        }
        // State members are collected after all top-level members.
        names.sort_unstable_by_key(|(_, range)| range.start);
    }
    DeclarationDocument {
        parsed: OnceLock::from(parsed),
        ..DeclarationDocument::new(text, names, dialect)
    }
}

/// Only the root and state blocks export members. Avoid scanning statement bodies.
fn exported_nodes(root: &SyntaxNode) -> impl Iterator<Item = SyntaxNode> {
    let state_members = root
        .children()
        .filter(|node| node.kind() == SyntaxKind::StateDecl)
        .flat_map(|state| state.children())
        .filter(|block| block.kind() == SyntaxKind::Block)
        .flat_map(|block| block.children());
    root.children().chain(state_members)
}

/// Accessor functions and locals belong to the enclosing member.
fn exported_member(node: &SyntaxNode, owner: &str) -> Option<(Symbol, TextRange)> {
    if node.kind() == SyntaxKind::StateDecl {
        let (name, range) = declaration_name(node, "state")?;
        return Some((
            Symbol::State {
                script: owner.into(),
                name,
            },
            range,
        ));
    }
    let (keyword, namespace) = match node.kind() {
        SyntaxKind::FunctionDecl => ("function", MemberNamespace::Callable),
        SyntaxKind::EventDecl => ("event", MemberNamespace::Callable),
        SyntaxKind::PropertyDecl => ("property", MemberNamespace::Property),
        SyntaxKind::VariableDecl => ("", MemberNamespace::Variable),
        _ => return None,
    };
    let parent = node.parent()?;
    let (name, range) = declaration_name(node, keyword)?;
    let symbol = match parent.kind() {
        SyntaxKind::Root => Symbol::Member {
            namespace,
            script: owner.into(),
            name,
        },
        SyntaxKind::Block if namespace == MemberNamespace::Callable => {
            let state = parent
                .parent()
                .filter(|owner| owner.kind() == SyntaxKind::StateDecl)?;
            Symbol::StateMember {
                script: owner.into(),
                state: declaration_name(&state, "state")?.0,
                name,
            }
        },
        _ => return None,
    };
    Some((symbol, range))
}

#[cfg(test)]
mod tests;
