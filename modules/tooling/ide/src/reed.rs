//! Reed editor views use physical syntax and the checker's source occurrences.
//! Generated helper methods and expanded calls have no editor identity.
use std::collections::BTreeMap;

use folio_analysis::AnalysisView;
use folio_hir::{ExpressionKind, MemberKind as HirKind, MemberNamespace, Symbol, Type};
use folio_reed::{BindingKind, FragmentKind, Member, MemberKind, Name, Parse, SyntaxKind as K};
use folio_source::{FileId, SourceSpan, TextRange};

use crate::{
    DocumentSymbol, Hover, IdeSnapshot, SemanticToken, SemanticTokenKind as Token, display_type,
};

pub(crate) mod help;

fn item(
    name: &Name,
    range: TextRange,
    kind: u32,
    detail: &str,
    children: Vec<DocumentSymbol>,
) -> DocumentSymbol {
    DocumentSymbol {
        name: name.text.clone(),
        selection_range: name.range,
        range,
        detail: detail.into(),
        kind,
        children,
    }
}

fn members(items: &[Member], module: bool) -> Vec<DocumentSymbol> {
    items
        .iter()
        .filter(|m| !m.name.text.is_empty())
        .map(|m| {
            let (kind, detail, children) = match &m.kind {
                MemberKind::Function(_) if module || m.modifiers.has("global") => {
                    (12, "fn", vec![])
                },
                MemberKind::Function(_) => (6, "fn", vec![]),
                MemberKind::Event(_) => (24, "event", vec![]),
                MemberKind::State(items) => (3, "state", members(items, false)),
                MemberKind::Enum {
                    flags, variants, ..
                } => (
                    10,
                    if *flags { "flags" } else { "enum" },
                    variants
                        .iter()
                        .filter(|variant| !variant.name.text.is_empty())
                        .map(|variant| {
                            let range = TextRange {
                                start: variant.name.range.start,
                                end: variant.value.range.end,
                            };
                            item(&variant.name, range, 22, "variant", vec![])
                        })
                        .collect(),
                ),
                MemberKind::Form { .. } => (13, "form", vec![]),
                MemberKind::Property(property) => (
                    7,
                    "property",
                    property
                        .accessors
                        .iter()
                        .map(|accessor| item(&accessor.name, accessor.range, 6, "accessor", vec![]))
                        .collect(),
                ),
                MemberKind::Binding(binding) => match binding.kind {
                    BindingKind::Const => (14, "const", vec![]),
                    BindingKind::Let => (8, "let", vec![]),
                    BindingKind::Var => (8, "var", vec![]),
                },
            };
            item(&m.name, m.range, kind, detail, children)
        })
        .collect()
}

pub(crate) fn outline(parse: &Parse) -> Vec<DocumentSymbol> {
    parse
        .fragments
        .iter()
        .filter(|f| !f.name.text.is_empty())
        .map(|fragment| {
            let (kind, detail) = match fragment.kind {
                FragmentKind::Script => (5, "script"),
                FragmentKind::Impl => (3, "impl"),
                FragmentKind::Module => (2, "module"),
            };
            item(
                &fragment.name,
                fragment.range,
                kind,
                detail,
                members(&fragment.members, fragment.kind == FragmentKind::Module),
            )
        })
        .collect()
}

pub(crate) fn spelling(view: &AnalysisView, span: SourceSpan) -> Option<&str> {
    view.text(span.file)?.get(span.range.start..span.range.end)
}

/// A named import can deliberately pin the original spelling (`A.F as F`).
/// Only its alias and bare uses keep that spelling. Qualified calls and the
/// imported path still have to follow a rename of the underlying declaration.
pub(crate) fn import_alias(view: &IdeSnapshot, at: SourceSpan, definition: SourceSpan) -> bool {
    let Some(parse) = view.analysis.reed_parse(at.file) else {
        return false;
    };
    let Some(fragment) = parse
        .fragments
        .iter()
        .find(|f| f.range.start <= at.range.start && at.range.end <= f.range.end)
    else {
        return false;
    };
    let Some(name) = spelling(&view.analysis, at) else {
        return false;
    };
    let Some(alias) = fragment
        .imports
        .iter()
        .filter_map(|i| i.alias.as_ref())
        .find(|a| a.text == name)
    else {
        return false;
    };
    if alias.range == at.range {
        return true;
    }
    let unqualified = at
        .range
        .start
        .try_into()
        .ok()
        .and_then(|offset| parse.syntax().token_at_offset(offset).right_biased())
        .and_then(|token| token.parent())
        .is_some_and(|parent| matches!(parent.kind(), K::NameExpr | K::TypeRef));
    unqualified
        && crate::symbol_at(view, at.file, alias.range.start)
            .is_some_and(|item| item.definition == Some(definition))
}

/// Extract a declaration without rewriting source identifiers into backend names.
/// Nested parameter defaults and types are part of the header.
fn header(parse: &Parse, source: &str, range: TextRange) -> Option<String> {
    let token = parse
        .syntax()
        .token_at_offset(range.start.try_into().ok()?)
        .right_biased()?;
    let node = token.parent()?.ancestors().find(|node| {
        matches!(
            node.kind(),
            K::ScriptDecl
                | K::ModuleDecl
                | K::FunctionDecl
                | K::EventDecl
                | K::PropertyDecl
                | K::Accessor
                | K::StateDecl
                | K::EnumDecl
                | K::Variant
                | K::FormDecl
                | K::BindingDecl
                | K::LocalStmt
                | K::LetCondition
                | K::ForStmt
                | K::Parameter
                | K::ImportDecl
        )
    })?;
    let start = usize::from(node.text_range().start());
    let end = node
        .children_with_tokens()
        .find(|child| {
            matches!(child.kind(), K::Block | K::Arrow | K::LBrace | K::Semicolon)
                || (child.kind() == K::Equals
                    && !matches!(node.kind(), K::Parameter | K::Variant | K::FormDecl))
        })
        .map_or(node.text_range().end(), |item| item.text_range().start());
    Some(source.get(start..usize::from(end))?.trim().to_owned())
}

pub(crate) fn parameter_label(
    view: &AnalysisView,
    member: &folio_hir::MemberFact,
    parameter: &folio_hir::ParameterFact,
) -> Option<String> {
    let parse = view.reed_parse(parameter.span.file)?;
    view.definition_id(member.span)?;
    header(
        &parse,
        view.text(parameter.span.file)?,
        parameter.span.range,
    )
}

pub(crate) fn source_hover(
    view: &IdeSnapshot,
    parse: &Parse,
    at: SourceSpan,
    symbol: &Symbol,
) -> Option<Hover> {
    let definition = view
        .analysis
        .reed_occurrences(at.file)
        .iter()
        .find(|item| item.span == at && item.declaration);
    let declaration = header(parse, view.analysis.text(at.file)?, at.range)?;
    let owner_script = parse
        .fragments
        .iter()
        .find(|f| f.range.start <= at.range.start && at.range.end <= f.range.end)
        .map(|f| f.name.text.clone());
    let mut details = Vec::new();
    if let Some(fact) = definition
        && !matches!(fact.ty, Type::Error | Type::Void | Type::None)
        && !matches!(
            symbol,
            Symbol::Script(_) | Symbol::SelfReceiver { .. } | Symbol::Enum { .. }
        )
    {
        details.push(format!("Type: {}", display_type(&fact.ty)));
    }
    Some(Hover {
        content: declaration.clone(),
        declaration,
        documentation: None,
        language: None,
        symbol: Some(symbol.clone()),
        details,
        owner_script,
        span: Some(at),
    })
}

pub(crate) fn hover(view: &IdeSnapshot, file: FileId, byte: usize) -> Option<Hover> {
    let root = view.analysis.reed_parse(file)?.syntax();
    if byte >= usize::from(root.text_range().end()) {
        return None;
    }
    let token = root.token_at_offset(byte.try_into().ok()?).right_biased()?;
    if token.kind() != K::Ident {
        return help::at(&token, file);
    }
    let Some(item) = crate::symbol_at(view, file, byte) else {
        return help::at(&token, file);
    };
    if let Symbol::SelfReceiver { script } | Symbol::ParentReceiver { script } = &item.symbol {
        let mut result = help::at(&token, file)?;
        result.declaration = format!("{}: {script}", token.text());
        result.content = result.declaration.clone();
        result.symbol = Some(item.symbol);
        return Some(result);
    }
    let mut result = if let Symbol::Intrinsic { name } = &item.symbol {
        let script = view.analysis.script_at(file, byte)?;
        let (body, expression) = script.expression_at(file, byte)?;
        let receiver = match expression.kind {
            ExpressionKind::Member { owner, .. }
            | ExpressionKind::ArrayLength { array: owner, .. } => {
                Some((&body[owner].ty, script.language))
            },
            _ => None,
        };
        crate::presentation::intrinsic_hover(name, receiver)?
    } else {
        crate::presentation::hover_at_definition(view, &item.symbol, item.definition)?
    };
    result.span = Some(item.span);
    Some(result)
}

/// Only a direct loop source can use the built-in reverse traversal.
pub(crate) fn loop_source(access: &folio_reed::SyntaxNode) -> bool {
    access
        .ancestors()
        .skip(1)
        .find(|node| !matches!(node.kind(), K::CallExpr | K::ParenExpr))
        .is_some_and(|node| node.kind() == K::ForStmt)
}

fn classify(view: &IdeSnapshot, item: &folio_analysis::ReedOccurrence) -> (Token, bool) {
    let member = item
        .definition
        .and_then(|at| view.analysis.definition_id(at))
        .and_then(|id| view.analysis.member(id));
    let kind = match &item.symbol {
        Symbol::Intrinsic { name } if name == "Length" => return (Token::Property, true),
        Symbol::Script(_)
            if item.definition.is_some_and(|at| {
                view.analysis.reed_parse(at.file).is_some_and(|parse| {
                    parse
                        .fragments
                        .iter()
                        .any(|f| f.name.range == at.range && f.kind == FragmentKind::Module)
                })
            }) =>
        {
            Token::Namespace
        },
        Symbol::Script(_) | Symbol::SelfReceiver { .. } | Symbol::ParentReceiver { .. } => {
            Token::Class
        },
        Symbol::State { .. } => Token::Namespace,
        Symbol::Enum { .. } => Token::Enum,
        Symbol::Variant { .. } => return (Token::EnumMember, true),
        Symbol::Form { .. } => return (Token::Variable, true),
        Symbol::Parameter { .. } => Token::Parameter,
        Symbol::Local { .. }
        | Symbol::Member {
            namespace: MemberNamespace::Variable,
            ..
        } => Token::Variable,
        Symbol::Member {
            namespace: MemberNamespace::Property,
            ..
        } => {
            let readonly = member.is_some_and(|m| {
                matches!(
                    m.kind,
                    HirKind::Property {
                        read_only: true,
                        ..
                    }
                )
            });
            return (Token::Property, readonly);
        },
        _ => match member.map(|m| &m.kind) {
            Some(HirKind::Function { event: true, .. }) => Token::Event,
            Some(HirKind::Function { global: true, .. }) => Token::Function,
            _ => Token::Method,
        },
    };
    (kind, false)
}

fn token_range(token: &folio_reed::SyntaxToken) -> TextRange {
    let range = token.text_range();
    TextRange {
        start: usize::from(range.start()),
        end: usize::from(range.end()),
    }
}

pub(crate) fn semantic_tokens(
    view: &IdeSnapshot,
    file: FileId,
    parse: &Parse,
) -> Vec<SemanticToken> {
    let mut tokens = BTreeMap::new();
    let mut add = |range: TextRange, kind, declaration: bool, readonly| {
        // An unresolved type falls back to a class. A resolved enum keeps its own token.
        if kind == Token::Class && !declaration && tokens.contains_key(&range.start) {
            return;
        }
        if range.start < range.end {
            tokens.insert(
                range.start,
                SemanticToken {
                    range,
                    kind,
                    declaration,
                    readonly,
                },
            );
        }
    };
    for occurrence in view.analysis.reed_occurrences(file) {
        if view.is_cancelled() {
            return Vec::new();
        }
        let (kind, readonly) = classify(view, occurrence);
        add(
            occurrence.span.range,
            kind,
            occurrence.declaration,
            readonly,
        );
    }
    for fragment in &parse.fragments {
        let namespace = fragment.kind == FragmentKind::Module;
        add(
            fragment.name.range,
            if namespace {
                Token::Namespace
            } else {
                Token::Class
            },
            fragment.kind != FragmentKind::Impl,
            false,
        );
        for member in &fragment.members {
            match &member.kind {
                MemberKind::State(_) => add(member.name.range, Token::Namespace, true, false),
                MemberKind::Enum { variants, .. } => {
                    add(member.name.range, Token::Enum, true, false);
                    for variant in variants {
                        add(variant.name.range, Token::EnumMember, true, true);
                    }
                },
                MemberKind::Form { .. } => add(member.name.range, Token::Variable, true, true),
                MemberKind::Binding(b) => add(
                    member.name.range,
                    Token::Variable,
                    true,
                    b.kind != BindingKind::Var,
                ),
                MemberKind::Function(_) if namespace => {
                    add(member.name.range, Token::Function, true, false);
                },
                _ => {},
            }
        }
    }
    for token in parse
        .syntax()
        .descendants_with_tokens()
        .filter_map(folio_reed::SyntaxElement::into_token)
        .filter(|t| t.kind() == K::Ident)
    {
        if view.is_cancelled() {
            return Vec::new();
        }
        let Some(node) = token.parent() else {
            continue;
        };
        let range = token_range(&token);
        if help::keyword(&token, &node) {
            add(range, Token::Keyword, false, false);
            continue;
        }
        match node.kind() {
            K::TypeRef => {
                let kind = if matches!(token.text(), "Int" | "Bool" | "Float" | "String") {
                    Token::Type
                } else {
                    Token::Class
                };
                add(range, kind, false, false);
            },
            K::LocalStmt | K::ForStmt | K::LetCondition | K::ArrayPattern => {
                let mutable = node.kind() == K::LocalStmt
                    && node.first_token().is_some_and(|t| t.text() == "var");
                add(range, Token::Variable, true, !mutable);
            },
            _ => {},
        }
    }
    tokens.into_values().collect()
}

#[cfg(test)]
mod tests;
