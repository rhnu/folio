//! Pure navigation and hover over supplied PSC snapshots and generated declarations.

use std::sync::Arc;

use folio_hir::{MemberNamespace, Symbol};
use folio_papyrus::{PapyrusDialect, SyntaxKind, SyntaxNode, SyntaxToken, parse};
use folio_source::TextRange;

use crate::{DeclarationDocument, Hover, IdeSnapshot, language_help, symbols::declaration_name};

/// Resolve the selected provider for a script, member or named argument.
pub fn symbol_script(symbol: &Symbol) -> Option<&str> {
    match symbol {
        Symbol::Script(script)
        | Symbol::SelfReceiver { script }
        | Symbol::ParentReceiver { script }
        | Symbol::Member { script, .. }
        | Symbol::StateMember { script, .. } => Some(script),
        Symbol::Parameter { owner, .. } => symbol_script(owner),
        _ => None,
    }
}

/// A selected dependency's source or its prefixed, read-only API presentation.
pub struct ExternalSource<'a>(Origin<'a>);

enum Origin<'a> {
    Psc {
        owner: &'a str,
        text: Arc<str>,
    },
    Generated {
        document: Arc<DeclarationDocument>,
        text: String,
        prefix: usize,
    },
}

impl<'a> ExternalSource<'a> {
    pub fn psc(owner: &'a str, text: Arc<str>) -> Self { Self(Origin::Psc { owner, text }) }

    pub fn generated(mut text: String, document: Arc<DeclarationDocument>) -> Self {
        let prefix = text.len();
        text.push_str(&document.text);
        Self(Origin::Generated {
            text,
            document,
            prefix,
        })
    }

    pub fn text(&self) -> &str {
        match &self.0 {
            Origin::Psc { text, .. } => text,
            Origin::Generated { text, .. } => text,
        }
    }

    pub fn symbol_at(
        &self,
        view: &IdeSnapshot,
        byte: usize,
        dialect: PapyrusDialect,
    ) -> Option<Symbol> {
        if let Some((symbol, _)) = self.mapped_declaration(byte) {
            return Some(symbol);
        }
        let (root, token) = self.token_at(byte, dialect)?;
        self.parsed_symbol(view, &root, &token, dialect)
    }

    /// Use the exact generated name span even for PEX declarations rendered in comments.
    /// For parsed declarations and language help, resolve one token in its CST context.
    pub fn hover(
        &self,
        view: &IdeSnapshot,
        byte: usize,
        dialect: PapyrusDialect,
    ) -> Option<(Hover, TextRange)> {
        if let Some((symbol, range)) = self.mapped_declaration(byte)
            && let Some(item) = crate::hover_symbol(view, &symbol)
        {
            return Some((item, range));
        }
        let (root, token) = self.token_at(byte, dialect)?;
        if let Some(symbol) = self.parsed_symbol(view, &root, &token, dialect)
            && let Some(item) = crate::hover_symbol(view, &symbol)
        {
            return Some((item, crate::symbols::token_range(&token)));
        }
        language_help::at(&token, dialect)
    }

    fn token_at(&self, byte: usize, dialect: PapyrusDialect) -> Option<(SyntaxNode, SyntaxToken)> {
        let text = self.text();
        if !text.is_char_boundary(byte) {
            return None;
        }
        let root = parse(text, dialect).syntax();
        let token = language_help::token_at(&root, byte)?;
        Some((root, token))
    }

    fn mapped_declaration(&self, byte: usize) -> Option<(Symbol, TextRange)> {
        let Origin::Generated {
            document, prefix, ..
        } = &self.0
        else {
            return None;
        };
        let offset = byte.checked_sub(*prefix)?;
        let (symbol, range) = document
            .declarations
            .iter()
            .find(|(_, range)| range.start <= offset && offset < range.end)?;
        Some((
            symbol.clone(),
            TextRange {
                start: prefix + range.start,
                end: prefix + range.end,
            },
        ))
    }

    fn parsed_symbol(
        &self,
        view: &IdeSnapshot,
        root: &SyntaxNode,
        token: &SyntaxToken,
        dialect: PapyrusDialect,
    ) -> Option<Symbol> {
        let symbol = declaration_candidate(root, token, dialect)?;
        if let Origin::Psc { owner, text } = &self.0
            && owner.eq_ignore_ascii_case(symbol_script(&symbol)?)
        {
            // A link to this PSC uses the same index as the uniqueness check.
            let document = view.psc_document_with(owner, Arc::clone(text), dialect, |text| {
                index_document(text, root)
            });
            if !matches!(symbol, Symbol::Script(_)) {
                return (document.span(&symbol) == Some(crate::symbols::token_range(token)))
                    .then_some(symbol);
            }
        }
        // Generated members have explicit mappings. Script references in imports,
        // inheritance clauses and types may point to another selected provider.
        matches!(symbol, Symbol::Script(_)).then_some(symbol)
    }
}

fn declaration_candidate(
    root: &SyntaxNode,
    token: &SyntaxToken,
    dialect: PapyrusDialect,
) -> Option<Symbol> {
    if token.kind() != SyntaxKind::Ident || !dialect.is_identifier(token.text()) {
        return None;
    }
    let range = crate::symbols::token_range(token);
    let parent = token.parent()?;
    match parent.kind() {
        SyntaxKind::TypeRef | SyntaxKind::ImportDecl => {
            return Some(Symbol::Script(token.text().into()));
        },
        SyntaxKind::ScriptDecl => {
            // Metadata flags can also be legal script names. Only names in
            // ScriptName and Extends positions refer to script definitions.
            let declared = ["scriptname", "extends"].iter().any(|word| {
                declaration_name(&parent, word).is_some_and(|(_, location)| location == range)
            });
            return declared.then(|| Symbol::Script(token.text().into()));
        },
        _ => {},
    }
    let script = root
        .children()
        .find(|node| node.kind() == SyntaxKind::ScriptDecl)?;
    let (owner, _) = declaration_name(&script, "scriptname")?;
    let (symbol, declaration) = exported_member(&parent, &owner)?;
    (declaration == range).then_some(symbol)
}

pub(crate) fn psc_document(text: Arc<str>, dialect: PapyrusDialect) -> DeclarationDocument {
    let root = parse(&text, dialect).syntax();
    index_document(text, &root)
}

fn index_document(text: Arc<str>, root: &SyntaxNode) -> DeclarationDocument {
    let mut names = Vec::new();
    if let Some(script) = root
        .children()
        .find(|node| node.kind() == SyntaxKind::ScriptDecl)
        && let Some((owner, range)) = declaration_name(&script, "scriptname")
    {
        names.push((Symbol::Script(owner.clone()), range));
        for node in exported_nodes(root) {
            let Some(member) = exported_member(&node, &owner) else {
                continue;
            };
            names.push(member);
            names.extend(
                node.children()
                    .filter(|n| n.kind() == SyntaxKind::ParameterList)
                    .flat_map(|list| list.children())
                    .filter_map(|parameter| exported_member(&parameter, &owner)),
            );
        }
    }
    DeclarationDocument::new(text, names)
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
    if node.kind() == SyntaxKind::Parameter {
        let callable = node.parent()?.parent()?;
        let (member, _) = exported_member(&callable, owner)?;
        let (name, range) = declaration_name(node, "")?;
        return Some((
            Symbol::Parameter {
                owner: Box::new(member),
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
