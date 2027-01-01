//! Reed editor views use physical syntax and the checker's source occurrences.
//! Generated helper methods and expanded calls have no editor identity.
use std::collections::{BTreeMap, HashMap};

use folio_analysis::AnalysisView;
use folio_hir::{ExpressionKind, MemberKind as HirKind, MemberNamespace, Symbol, Type};
use folio_reed::{BindingKind, FragmentKind, MemberKind, Parse, SyntaxKind as K};
use folio_source::{FileId, SourceSpan, TextRange};

use crate::{Hover, IdeSnapshot, SemanticToken, SemanticTokenKind as Token, display_type};

pub(crate) mod calls;
pub(crate) mod execution;
pub(crate) mod help;

mod outline;
pub(crate) use outline::outline;

pub(crate) fn spelling(view: &AnalysisView, span: SourceSpan) -> Option<&str> {
    view.text(span.file)?.get(span.range.start..span.range.end)
}

fn fragment_at(parse: &Parse, at: SourceSpan) -> Option<&folio_reed::Fragment> {
    parse
        .fragments
        .iter()
        .find(|f| f.range.start <= at.range.start && at.range.end <= f.range.end)
}

/// A named import can deliberately pin the original spelling (`A.F as F`).
/// Preserve aliases at their uses, including receiver calls. A qualified
/// static call still follows a rename of the underlying declaration.
pub(crate) fn import_alias(view: &IdeSnapshot, at: SourceSpan, definition: SourceSpan) -> bool {
    let Some(parse) = view.analysis.reed_parse(at.file) else {
        return false;
    };
    let Some(fragment) = fragment_at(&parse, at) else {
        return false;
    };
    let Some(name) = spelling(&view.analysis, at) else {
        return false;
    };
    let parent = at
        .range
        .start
        .try_into()
        .ok()
        .and_then(|offset| parse.syntax().token_at_offset(offset).right_biased())
        .and_then(|token| token.parent())
        .map(|parent| parent.kind());
    fragment.imports.iter().any(|import| {
        let Some(alias) = &import.alias else {
            return false;
        };
        alias.text == name
            && (alias.range == at.range
                || (if import.extension {
                    parent == Some(K::MemberExpr)
                        && calls::bound(view.analysis(), at).is_some_and(|call| call.extension)
                } else {
                    matches!(parent, Some(K::NameExpr | K::TypeRef))
                }) && view.analysis().definition(at.file, alias.range.start) == Some(definition))
    })
}

/// Extract a declaration without rewriting source identifiers into backend names.
/// Nested parameter defaults and types are part of the header.
fn declaration_node(parse: &Parse, range: TextRange) -> Option<folio_reed::SyntaxNode> {
    let token = parse
        .syntax()
        .token_at_offset(range.start.try_into().ok()?)
        .right_biased()?;
    token.parent()?.ancestors().find(|node| {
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
                | K::MatchPattern
                | K::ForStmt
                | K::Parameter
                | K::ImportDecl
        )
    })
}

/// Only the declaration itself contributes to the preview, never an accessor body.
fn header(node: &folio_reed::SyntaxNode, source: &str) -> Option<String> {
    let start = usize::from(node.text_range().start());
    let constant = matches!(node.kind(), K::BindingDecl | K::LocalStmt)
        && node
            .children_with_tokens()
            .any(|it| it.kind() == K::Ident && it.as_token().is_some_and(|t| t.text() == "const"));
    let end = node
        .children_with_tokens()
        .find(|child| {
            matches!(child.kind(), K::Block | K::Arrow | K::LBrace | K::Semicolon)
                || (child.kind() == K::Equals
                    && !constant
                    && !matches!(
                        node.kind(),
                        K::Parameter | K::Variant | K::FormDecl | K::EventDecl
                    ))
        })
        .map_or(node.text_range().end(), |item| item.text_range().start());
    let mut result = source.get(start..usize::from(end))?.trim().to_owned();
    if node.kind() == K::PropertyDecl {
        let mut accessors = node
            .children()
            .filter(|child| child.kind() == K::Accessor)
            .filter_map(|child| header(&child, source))
            .collect::<Vec<_>>();
        if node.children_with_tokens().any(|it| it.kind() == K::Arrow) {
            accessors.push("get".to_owned());
        }
        if !accessors.is_empty() {
            result.push_str(" { ");
            result.push_str(&accessors.join("; "));
            result.push_str("; }");
        }
    }
    Some(result)
}

/// Each binding in a shared let has its own header and optional annotation.
/// Selecting a slot returns the enclosing array pattern as its declaration.
fn let_header(
    node: &folio_reed::SyntaxNode,
    at: SourceSpan,
) -> Option<(std::ops::Range<usize>, bool)> {
    if !matches!(node.kind(), K::LetCondition | K::LocalStmt) || node.first_token()?.text() != "let"
    {
        return None;
    }
    let pattern = node.child_or_token_at_range(rowan::TextRange::new(
        at.range.start.try_into().ok()?,
        at.range.end.try_into().ok()?,
    ))?;
    let annotation = std::iter::successors(
        pattern.next_sibling_or_token(),
        folio_reed::SyntaxElement::next_sibling_or_token,
    )
    .take_while(|item| !matches!(item.kind(), K::Equals | K::Comma | K::Semicolon))
    .find(|item| item.kind() == K::TypeRef);
    let start = usize::from(pattern.text_range().start());
    let end = usize::from(annotation.as_ref().unwrap_or(&pattern).text_range().end());
    Some((start..end, annotation.is_some()))
}

/// Unannotated declarations that have a source-level type to show. Parameter
/// types and types nested inside initializers belong to separate syntax nodes.
fn inferred_position(node: &folio_reed::SyntaxNode, at: SourceSpan) -> Option<usize> {
    if let Some((_, annotated)) = let_header(node, at) {
        return (!annotated).then_some(at.range.end);
    }
    if node.children().any(|c| c.kind() == K::TypeRef) {
        return None;
    }
    match node.kind() {
        K::FunctionDecl => node
            .children()
            .find(|c| c.kind() == K::ParameterList)
            .and_then(|params| params.last_token())
            .filter(|token| token.kind() == K::RParen)
            .map(|token| token_range(&token).end),
        K::LetCondition | K::LocalStmt | K::BindingDecl | K::ForStmt | K::MatchPattern => {
            Some(at.range.end)
        },
        K::Parameter if node.first_token()?.text() != "_" => Some(at.range.end),
        _ => None,
    }
}

/// Use only physical, unannotated declarations. A module helper can have
/// multiple runtime copies, all referring to the same source binding.
pub fn inferred_type_hints(
    view: &AnalysisView,
    file: FileId,
    range: TextRange,
) -> Vec<crate::InlayHint> {
    let Some(parse) = view.reed_parse(file) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for item in view.reed_occurrences(file) {
        if !item.declaration
            || item.span.range.start > range.end
            || matches!(item.ty, Type::Error | Type::None | Type::Void | Type::Never)
            || !matches!(
                item.symbol,
                Symbol::Local { .. }
                    | Symbol::Member { .. }
                    | Symbol::StateMember { .. }
                    | Symbol::Parameter { .. }
            )
        {
            continue;
        }
        let Some(byte) = declaration_node(&parse, item.span.range)
            .and_then(|n| inferred_position(&n, item.span))
        else {
            continue;
        };
        if (range.start..=range.end).contains(&byte) {
            result.push(crate::InlayHint {
                byte,
                label: format!(": {}", display_type(&item.ty)),
                kind: crate::InlayKind::Type,
            });
        }
    }
    result.sort_by_key(|hint| hint.byte);
    result.dedup();
    result
}

pub(crate) fn parameter_label(
    view: &AnalysisView,
    member: &folio_hir::MemberFact,
    parameter: &folio_hir::ParameterFact,
) -> Option<String> {
    let parse = view.reed_parse(parameter.span.file)?;
    view.definition_id(member.span)?;
    header(
        &declaration_node(&parse, parameter.span.range)?,
        view.text(parameter.span.file)?,
    )
}

/// Abbreviated event headers bind local names. A caller must use the inherited
/// parameter names, including slots the handler ignores with `_`.
pub(crate) fn event_signature(
    view: &AnalysisView,
    member: &folio_hir::MemberFact,
) -> Option<(String, Vec<String>)> {
    if !matches!(member.kind, HirKind::Function { event: true, .. }) {
        return None;
    }
    view.definition_id(member.span)?;
    let parse = view.reed_parse(member.span.file)?;
    let event = declaration_node(&parse, member.span.range)?;
    let parameters = event.children().find(|n| n.kind() == K::ParameterList)?;
    if !parameters.children().any(|p| {
        p.kind() == K::Parameter
            && (p.first_token().is_some_and(|t| t.text() == "_")
                || !p.children().any(|n| n.kind() == K::TypeRef))
    }) {
        return None;
    }
    let name = spelling(view, member.span)?;
    let labels = member
        .parameters
        .iter()
        .map(|p| {
            crate::presentation::typed_parameter(
                &p.name,
                &p.ty,
                &p.default,
                folio_hir::SourceLanguage::Reed,
            )
        })
        .collect::<Vec<_>>();
    Some((format!("event {name}({})", labels.join(", ")), labels))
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
    let node = declaration_node(parse, at.range)?;
    let source = view.analysis.text(at.file)?;
    let mut declaration = if let Some((range, _)) = let_header(&node, at) {
        format!("let {}", source.get(range)?)
    } else {
        header(&node, source)?
    };
    let owner_script = fragment_at(parse, at).map(|f| f.name.text.clone());
    let mut type_info = None;
    if let Some(fact) = definition
        && !matches!(fact.ty, Type::Error | Type::Void | Type::None)
    {
        if matches!(symbol, Symbol::Form { .. }) {
            type_info = Some(crate::TypeInfo::Read(fact.ty.clone()));
        } else if inferred_position(&node, at).is_some() {
            if node.kind() == K::FunctionDecl {
                declaration.push_str(": ");
                declaration.push_str(&display_type(&fact.ty));
            } else {
                type_info = Some(crate::TypeInfo::Inferred(fact.ty.clone()));
            }
        }
    }
    Some(Hover {
        source: folio_hir::SourceLanguage::Reed,
        type_info,
        declaration,
        documentation: match symbol {
            Symbol::Form { .. } => help::completion("form"),
            Symbol::ModEvent { .. } => Some(help::event_contract().into()),
            _ => None,
        },
        language: None,
        symbol: Some(symbol.clone()),
        details: Vec::new(),
        owner_script,
        span: Some(at),
    })
}

/// Keep the source contract intact when the compiler narrows a binding or
/// treats a foreign reference as nullable at this call site.
pub(crate) fn at_use(item: &mut Hover, view: &AnalysisView, ty: &Type, first: Option<&Type>) {
    if matches!(ty, Type::Void | Type::Error | Type::None)
        || matches!(
            item.symbol,
            Some(Symbol::Intrinsic { .. } | Symbol::Enum { .. } | Symbol::Script(_))
        )
    {
        return;
    }
    if let (Some(at), Some(first)) = (item.span, first)
        && let Some((signature, _)) = calls::specialized_signature(view, at, first)
    {
        item.declaration = signature;
        return;
    }
    let differs = match item.source {
        folio_hir::SourceLanguage::Reed => item
            .span
            .and_then(|at| view.type_at(at.file, at.range.start))
            .is_some_and(|declared| declared != *ty),
        folio_hir::SourceLanguage::Papyrus(_) => matches!(ty, Type::Nullable(_)),
    };
    if differs {
        item.type_info = Some(crate::TypeInfo::Here(ty.clone()));
    }
}

pub(crate) fn hover(view: &IdeSnapshot, file: FileId, byte: usize) -> Option<Hover> {
    let root = view.analysis.reed_parse(file)?.syntax();
    if byte >= usize::from(root.text_range().end()) {
        return None;
    }
    let token = root.token_at_offset(byte.try_into().ok()?).right_biased()?;
    let shorthand = token.kind() == K::Dot
        && token
            .parent()
            .is_some_and(|node| node.kind() == K::Argument);
    if token.kind() != K::Ident && !shorthand {
        return help::at(&token, file);
    }
    let Some(item) = crate::symbol_at(view, file, byte) else {
        return help::at(&token, file);
    };
    if let Symbol::SelfReceiver { script } | Symbol::ParentReceiver { script } = &item.symbol {
        let mut result = help::at(&token, file)?;
        result.declaration = format!("{}: {script}", token.text());
        result.symbol = Some(item.symbol);
        return Some(result);
    }
    let mut result = if let Symbol::Intrinsic { name } = &item.symbol {
        let script = view.analysis.script_at(file, byte)?;
        let (body, expression) = script.expression_at(file, byte)?;
        let receiver = match expression.kind {
            ExpressionKind::Member { owner, .. }
            | ExpressionKind::ArrayLength { array: owner, .. } => Some(&body[owner].ty),
            _ => None,
        };
        crate::presentation::intrinsic_in(name, receiver, script.language)?
    } else {
        crate::presentation::hover_at_definition(view, &item.symbol, item.definition)?
    };
    if shorthand {
        result
            .details
            .push("Named argument. The identifier after the dot supplies the value.".into());
    }
    let call = match &item.symbol {
        Symbol::Member {
            namespace: MemberNamespace::Callable,
            ..
        } => calls::bound(view.analysis(), item.span),
        _ => None,
    };
    if let Some(ty) = view.analysis.type_at(file, byte) {
        at_use(
            &mut result,
            &view.analysis,
            &ty,
            call.as_ref().map(|call| &call.first),
        );
    }
    if let Some(access) = token.parent().filter(|node| node.kind() == K::MemberExpr)
        && call.is_some_and(|call| call.extension)
    {
        calls::describe_extension(view, &mut result);
        if access
            .children_with_tokens()
            .any(|part| part.kind() == K::SafeDot)
        {
            result
                .details
                .push("A none receiver skips argument evaluation and the call.".into());
        }
    }
    view.execution()
        .describe(view, &item, &token, &mut result.details);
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

/// Declaration identity survives shadowing, imports and split implementations.
fn readonly_binding(view: &AnalysisView, at: SourceSpan) -> Option<bool> {
    let node = view
        .reed_parse(at.file)?
        .syntax()
        .token_at_offset(at.range.start.try_into().ok()?)
        .right_biased()?
        .parent()?;
    match node.kind() {
        K::ForStmt | K::LetCondition | K::ArrayPattern => Some(true),
        K::LocalStmt | K::BindingDecl => node
            .children_with_tokens()
            .filter_map(folio_reed::SyntaxElement::into_token)
            .find_map(|word| match word.text() {
                "let" | "const" => Some(true),
                "var" => Some(false),
                _ => None,
            }),
        _ => None,
    }
}

fn classify(
    view: &IdeSnapshot,
    item: &folio_analysis::ReedOccurrence,
    bindings: &mut HashMap<SourceSpan, bool>,
) -> (Token, bool) {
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
        Symbol::ModEvent { .. } => return (Token::Event, true),
        Symbol::Parameter { .. } => return (Token::Parameter, true),
        Symbol::Local { .. }
        | Symbol::Member {
            namespace: MemberNamespace::Variable,
            ..
        } => {
            let readonly = item.definition.is_some_and(|at| {
                *bindings
                    .entry(at)
                    .or_insert_with(|| readonly_binding(&view.analysis, at).unwrap_or(false))
            });
            return (Token::Variable, readonly);
        },
        Symbol::Member {
            namespace: MemberNamespace::Property,
            ..
        } => {
            let readonly = match member.map(|m| &m.kind) {
                Some(HirKind::Property { read_only, .. }) => *read_only,
                _ => crate::presentation::external_member(view, &item.symbol)
                    .is_some_and(folio_format_declarations::Member::is_read_only),
            };
            return (Token::Property, readonly);
        },
        _ => match member.map(|m| &m.kind) {
            Some(HirKind::Function { event: true, .. }) => Token::Event,
            Some(
                HirKind::Function { global: true, .. } | HirKind::UnknownCallable { global: true },
            ) => Token::Function,
            None => match crate::presentation::external_member(view, &item.symbol) {
                Some(external) if external.is_global() => Token::Function,
                Some(external)
                    if external.kind() == folio_format_declarations::MemberKind::Event =>
                {
                    Token::Event
                },
                _ => Token::Method,
            },
            _ => Token::Method,
        },
    };
    (kind, false)
}

pub(crate) fn token_range(token: &folio_reed::SyntaxToken) -> TextRange {
    let range = token.text_range();
    TextRange {
        start: usize::from(range.start()),
        end: usize::from(range.end()),
    }
}

fn type_token(name: &str) -> Token {
    match name {
        "Int" | "Bool" | "Float" | "String" => Token::Type,
        _ => Token::Class,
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
    let mut bindings = HashMap::new();
    for occurrence in view.analysis.reed_occurrences(file) {
        if view.is_cancelled() {
            return Vec::new();
        }
        let (kind, readonly) = classify(view, occurrence, &mut bindings);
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
                MemberKind::Event(_) if namespace => {
                    add(member.name.range, Token::Event, true, true);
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
            K::TypeRef => add(range, type_token(token.text()), false, false),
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
