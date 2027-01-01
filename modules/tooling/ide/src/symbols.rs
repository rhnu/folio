//! Editor symbol views derived from the parser and the shared typed HIR.

use std::{borrow::Cow, collections::HashMap};

use folio_hir::{
    Argument, Body, Dispatch, ExpressionFact, ExpressionKind, MemberFact, MemberKind,
    ParameterDefault, ParameterFact, Script, Symbol, SymbolKey, Type,
};
use folio_papyrus::{FunctionAst, SyntaxKind, SyntaxNode, declaration_header};
use folio_source::{FileId, SourceSpan, TextRange};

use crate::{IdeSnapshot, display_type, navigation::name as symbol_name};

fn contains(span: SourceSpan, byte: usize) -> bool {
    span.range.start <= byte && byte < span.range.end
}

fn node_range(node: &SyntaxNode) -> TextRange {
    let range = node.text_range();
    TextRange {
        start: usize::from(range.start()),
        end: usize::from(range.end()),
    }
}

pub(crate) fn token_range(token: &folio_papyrus::SyntaxToken) -> TextRange {
    let range = token.text_range();
    TextRange {
        start: usize::from(range.start()),
        end: usize::from(range.end()),
    }
}

/// Returns the script that owns a bound symbol, including locals and parameters.
pub(crate) fn owner_script(symbol: &Symbol) -> Option<String> {
    match symbol {
        Symbol::Script(name)
        | Symbol::SelfReceiver { script: name }
        | Symbol::ParentReceiver { script: name } => Some(name.clone()),
        Symbol::Member { script, .. }
        | Symbol::Enum { script, .. }
        | Symbol::Variant { script, .. }
        | Symbol::Form { script, .. }
        | Symbol::ModEvent { script, .. }
        | Symbol::State { script, .. }
        | Symbol::StateMember { script, .. }
        | Symbol::PropertyAccessor { script, .. } => Some(script.clone()),
        Symbol::Parameter { owner, .. } | Symbol::Local { owner, .. } => owner_script(owner),
        Symbol::Intrinsic { .. } => None,
    }
}

fn members(script: &Script) -> impl Iterator<Item = &MemberFact> {
    script
        .members
        .iter()
        .chain(script.inherited_members())
        .chain(&script.referenced_members)
}

pub(crate) fn find_member<'a>(script: &'a Script, symbol: &Symbol) -> Option<&'a MemberFact> {
    let key = SymbolKey::new(symbol);
    members(script).find(|member| SymbolKey::new(&member.symbol) == key)
}

/// Batch queries reuse member identities without walking all SDK members per expression.
pub(crate) struct MemberIndex<'a>(HashMap<SymbolKey, &'a MemberFact>);

impl<'a> MemberIndex<'a> {
    pub(crate) fn new(script: &'a Script) -> Self {
        let mut index = HashMap::new();
        for member in members(script) {
            index
                .entry(SymbolKey::new(&member.symbol))
                .or_insert(member);
        }
        Self(index)
    }

    fn get(&self, symbol: &Symbol) -> Option<&'a MemberFact> {
        self.0.get(&SymbolKey::new(symbol)).copied()
    }

    /// Only checked calls have a target and a usable parameter map.
    pub(crate) fn call<'b>(
        &self,
        view: &'a folio_analysis::AnalysisView,
        body: &Body,
        expression: &'b ExpressionFact,
    ) -> Option<(Cow<'a, MemberFact>, &'b [Argument])> {
        let ExpressionKind::Call {
            callee,
            target: Some(target),
            arguments,
            ..
        } = &expression.kind
        else {
            return None;
        };
        let callee = &body[*callee];
        let binding = callee.binding.as_ref()?;
        let member = if matches!(binding.symbol, Symbol::Intrinsic { .. }) {
            let receiver = intrinsic_receiver(body, &target.dispatch);
            let language = view.language(callee.span.file)?;
            Cow::Owned(crate::presentation::intrinsic_call_member(
                callee,
                receiver.map(|ty| (ty, language)),
            )?)
        } else if let Some(at) = binding.definition
            && let Some(member) = view.definition_id(at).and_then(|id| view.member(id))
            && (crate::navigation::same(&member.symbol, &binding.symbol)
                || (view.language(at.file) == Some(folio_profiles::SourceLanguage::Reed)
                    && matches!(member.kind, MemberKind::Function { .. })))
        {
            Cow::Borrowed(member)
        } else {
            Cow::Borrowed(self.get(&binding.symbol)?)
        };
        Some((member, arguments))
    }
}

fn intrinsic_receiver<'a>(body: &'a Body, dispatch: &Dispatch) -> Option<&'a Type> {
    match *dispatch {
        Dispatch::ArrayFind { array, .. } => Some(&body[array].ty),
        Dispatch::Method {
            receiver: Some(owner),
        } => Some(&body[owner].ty),
        _ => None,
    }
}

/// Parameter facts from API declarations may use a caller's span. Only look
/// through to the spelling for a member with an actual Reed source definition.
/// Events can give inherited slots a different name inside their implementation.
pub(crate) fn parameter_name<'a>(
    view: &'a folio_analysis::AnalysisView,
    member: &MemberFact,
    parameter: &'a ParameterFact,
) -> &'a str {
    if view.language(member.span.file) == Some(folio_profiles::SourceLanguage::Reed)
        && !matches!(member.kind, MemberKind::Function { event: true, .. })
        && view.definition_id(member.span).is_some()
        && let Some(name) = crate::reed::spelling(view, parameter.span)
        && folio_reed::is_identifier(name)
    {
        name
    } else {
        &parameter.name
    }
}

fn parameter_label(parameter: &ParameterFact) -> String {
    let default = match &parameter.default {
        ParameterDefault::Literal(value) => format!(" = {}", value.spelling()),
        ParameterDefault::Required => String::new(),
        ParameterDefault::Unknown => " = ?".into(),
    };
    format!(
        "{} {}{default}",
        display_type(&parameter.ty),
        parameter.name
    )
}

pub(crate) fn signature(member: &MemberFact) -> String {
    let name = symbol_name(&member.symbol);
    let args = member
        .parameters
        .iter()
        .map(parameter_label)
        .collect::<Vec<_>>()
        .join(", ");
    let base = match member.kind {
        MemberKind::Function { event: true, .. } => format!("Event {name}({args})"),
        MemberKind::UnknownCallable { .. } if member.ty == Type::Void => {
            format!("Callable {name}({args})")
        },
        MemberKind::UnknownCallable { .. } => {
            format!("{} Callable {name}({args})", display_type(&member.ty))
        },
        MemberKind::Function { .. } if member.ty == Type::Void => {
            format!("Function {name}({args})")
        },
        MemberKind::Function { .. } => {
            format!("{} Function {name}({args})", display_type(&member.ty))
        },
        MemberKind::Property { .. } => format!("{} Property {name}", display_type(&member.ty)),
        MemberKind::Variable => format!("{} {name}", display_type(&member.ty)),
    };
    let global = matches!(
        member.kind,
        MemberKind::Function { global: true, .. } | MemberKind::UnknownCallable { global: true }
    );
    if member.flags.is_empty() && global {
        format!("{base} Global")
    } else if member.flags.is_empty() {
        base
    } else {
        format!("{base} {}", member.flags.join(" "))
    }
}

/// Formats a resolved symbol with its name and callable shape where available.
pub(crate) fn describe_symbol(script: &Script, symbol: &Symbol, ty: &Type) -> String {
    let owner = owner_script(symbol);
    let header = if let Some(member) = find_member(script, symbol) {
        signature(member)
    } else {
        match symbol {
            Symbol::Script(name) | Symbol::SelfReceiver { script: name } => {
                format!("script {name}")
            },
            Symbol::Intrinsic { name } => crate::presentation::intrinsic_hover(name, None)
                .map_or_else(
                    || format!("{name}: {}", display_type(ty)),
                    |hover| hover.declaration,
                ),
            _ => format!("{}: {}", symbol_name(symbol), display_type(ty)),
        }
    };
    match symbol {
        Symbol::Member { .. } | Symbol::StateMember { .. } | Symbol::PropertyAccessor { .. } => {
            format!("{}\nDeclared in {}", header, owner.unwrap_or_default())
        },
        Symbol::Parameter { .. } => format!("parameter {header}"),
        Symbol::Local { .. } => format!("local {header}"),
        _ => header,
    }
}

/// Finds a script name written as a type, import, or parent without inventing a binding.
pub(crate) fn script_reference(
    view: &IdeSnapshot,
    file: FileId,
    byte: usize,
) -> Option<(String, SourceSpan)> {
    let parse = view.analysis.parse(file)?;
    let token = parse
        .syntax()
        .token_at_offset(byte.try_into().ok()?)
        .right_biased()?;
    if !contains(
        SourceSpan {
            file,
            range: token_range(&token),
        },
        byte,
    ) {
        return None;
    }
    let script = view.analysis.hir(file)?;
    script_reference_token(&script, file, &token)
}

/// Classifies an already visited token, keeping occurrence enumeration to one syntax walk.
pub(crate) fn script_reference_token(
    script: &Script,
    file: FileId,
    token: &folio_papyrus::SyntaxToken,
) -> Option<(String, SourceSpan)> {
    if token.kind() != SyntaxKind::Ident {
        return None;
    }
    let parent = token.parent()?;
    let name = token.text();
    let eligible = parent.kind() == SyntaxKind::TypeRef
        || (parent.kind() == SyntaxKind::ImportDecl && !name.eq_ignore_ascii_case("import"))
        || (parent.kind() == SyntaxKind::ScriptDecl
            && script
                .parent
                .as_ref()
                .is_some_and(|item| contains(item.span, token_range(token).start)));
    if !eligible
        || ["int", "float", "bool", "string", "none"]
            .iter()
            .any(|item| name.eq_ignore_ascii_case(item))
    {
        return None;
    }
    Some((
        name.to_string(),
        SourceSpan {
            file,
            range: token_range(token),
        },
    ))
}

/// Navigates only to physical source spans; external declaration carriers have no `FileId`.
pub fn source_declaration(view: &IdeSnapshot, file: FileId, byte: usize) -> Option<SourceSpan> {
    crate::symbol_at(view, file, byte)?.definition
}

/// Keep the wire indices and the advertised legend in the same order.
macro_rules! semantic_kinds {
    ($($kind:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #[repr(u32)]
        pub enum SemanticTokenKind { $($kind),+ }

        impl SemanticTokenKind {
            pub const LEGEND: &'static [&'static str] = &[$($name),+];

            pub const fn index(self) -> u32 { self as u32 }
        }
    };
}

semantic_kinds! {
    Class => "class",
    Type => "type",
    Namespace => "namespace",
    Function => "function",
    Method => "method",
    Event => "event",
    Property => "property",
    Variable => "variable",
    Parameter => "parameter",
    Keyword => "keyword",
    Enum => "enum",
    EnumMember => "enumMember",
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SemanticToken {
    pub range: TextRange,
    pub kind: SemanticTokenKind,
    pub declaration: bool,
    pub readonly: bool,
}

impl SemanticToken {
    pub const MODIFIERS: &'static [&'static str] = &["declaration", "readonly"];

    pub fn modifier_bits(self) -> u32 {
        u32::from(self.declaration) | (u32::from(self.readonly) << 1)
    }
}

fn classify(index: &MemberIndex<'_>, symbol: &Symbol) -> (SemanticTokenKind, bool) {
    let kind = match symbol {
        Symbol::Script(_) | Symbol::SelfReceiver { .. } | Symbol::ParentReceiver { .. } => {
            SemanticTokenKind::Class
        },
        Symbol::State { .. } => SemanticTokenKind::Namespace,
        Symbol::Enum { .. } => SemanticTokenKind::Enum,
        Symbol::Variant { .. } => return (SemanticTokenKind::EnumMember, true),
        Symbol::Form { .. } => return (SemanticTokenKind::Variable, true),
        Symbol::ModEvent { .. } => return (SemanticTokenKind::Event, true),
        Symbol::Intrinsic { .. } => SemanticTokenKind::Method,
        Symbol::Member { .. } | Symbol::StateMember { .. } | Symbol::PropertyAccessor { .. } => {
            match index.get(symbol).map(|item| &item.kind) {
                Some(MemberKind::Function { event: true, .. }) => SemanticTokenKind::Event,
                Some(
                    MemberKind::Function { global: true, .. }
                    | MemberKind::UnknownCallable { global: true },
                ) => SemanticTokenKind::Function,
                Some(MemberKind::Function { .. } | MemberKind::UnknownCallable { .. }) => {
                    SemanticTokenKind::Method
                },
                Some(MemberKind::Property { read_only, .. }) => {
                    return (SemanticTokenKind::Property, *read_only);
                },
                Some(MemberKind::Variable) | None => SemanticTokenKind::Variable,
            }
        },
        Symbol::Parameter { .. } => SemanticTokenKind::Parameter,
        Symbol::Local { .. } => SemanticTokenKind::Variable,
    };
    (kind, false)
}

/// Classifies identifiers using typed bindings, plus parser roles for type names.
pub fn semantic_tokens(view: &IdeSnapshot, file: FileId) -> Vec<SemanticToken> {
    if let Some(parse) = view.analysis.reed_parse(file) {
        return crate::reed::semantic_tokens(view, file, &parse);
    }
    let Some(script) = view.analysis.hir(file) else {
        return Vec::new();
    };
    let mut tokens = std::collections::BTreeMap::<(usize, usize), SemanticToken>::new();
    let mut add = |range: TextRange, kind, declaration, readonly| {
        if range.start < range.end {
            tokens.insert(
                (range.start, range.end),
                SemanticToken {
                    range,
                    kind,
                    declaration,
                    readonly,
                },
            );
        }
    };
    if let Some(parse) = view.analysis.parse(file)
        && let folio_hir::SourceLanguage::Papyrus(dialect) = script.language
    {
        for node in parse.syntax().descendants() {
            if view.is_cancelled() {
                return Vec::new();
            }
            if node.kind() == SyntaxKind::StateDecl
                && let Some((_, range)) = declaration_name(&node, "state")
            {
                add(range, SemanticTokenKind::Namespace, true, false);
            }
            for token in node
                .children_with_tokens()
                .filter_map(folio_papyrus::SyntaxElement::into_token)
                .filter(|token| token.kind() == SyntaxKind::Ident)
            {
                let word = token.text();
                let kind = if ["Int", "Float", "Bool", "String"]
                    .iter()
                    .any(|name| word.eq_ignore_ascii_case(name))
                {
                    SemanticTokenKind::Type
                } else if node.kind() == SyntaxKind::TypeRef
                    || (node.kind() == SyntaxKind::ImportDecl
                        && !word.eq_ignore_ascii_case("import"))
                {
                    SemanticTokenKind::Class
                } else if node.kind() != SyntaxKind::LiteralExpr
                    && (dialect.is_keyword(word)
                        || dialect
                            .standard_flag(word)
                            .is_some_and(|flag| crate::language_help::standard_flag(&token, flag)))
                {
                    SemanticTokenKind::Keyword
                } else {
                    continue;
                };
                add(token_range(&token), kind, false, false);
            }
        }
    }
    if let Some(parent) = &script.parent {
        add(parent.span.range, SemanticTokenKind::Class, false, false);
    }
    let index = MemberIndex::new(&script);
    for occurrence in crate::navigation::occurrences(view, file) {
        let (kind, readonly) = classify(&index, &occurrence.symbol);
        add(
            occurrence.span.range,
            kind,
            occurrence.definition == Some(occurrence.span),
            readonly,
        );
    }
    for (_, expression) in script.expressions() {
        if let ExpressionKind::ArrayLength { name, .. } = &expression.kind {
            add(name.span.range, SemanticTokenKind::Property, false, true);
        }
    }
    tokens.into_values().collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "TextRange")]
struct OutlineRange {
    start: usize,
    end: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DocumentSymbol {
    pub name: String,
    pub detail: String,
    pub kind: u32,
    #[serde(with = "OutlineRange")]
    pub range: TextRange,
    #[serde(with = "OutlineRange")]
    pub selection_range: TextRange,
    pub children: Vec<Self>,
}

/// LSP `SymbolKind` values shared by both syntax-only outlines.
pub(crate) mod outline_kind {
    pub const MODULE: u32 = 2;
    pub const NAMESPACE: u32 = 3;
    pub const CLASS: u32 = 5;
    pub const METHOD: u32 = 6;
    pub const PROPERTY: u32 = 7;
    pub const FIELD: u32 = 8;
    pub const ENUM: u32 = 10;
    pub const FUNCTION: u32 = 12;
    pub const CONSTANT: u32 = 14;
    pub const ENUM_MEMBER: u32 = 22;
    pub const EVENT: u32 = 24;
}

pub(crate) fn declaration_name(node: &SyntaxNode, keyword: &str) -> Option<(String, TextRange)> {
    let mut after = keyword.is_empty();
    for token in node
        .children_with_tokens()
        .filter_map(folio_papyrus::SyntaxElement::into_token)
    {
        if token.kind() != SyntaxKind::Ident {
            continue;
        }
        if after {
            return Some((token.text().into(), token_range(&token)));
        }
        after = token.text().eq_ignore_ascii_case(keyword);
    }
    None
}

fn outline_detail(node: &SyntaxNode, selection: TextRange) -> String {
    let words = || {
        node.children_with_tokens()
            .take_while(|part| !matches!(part.kind(), SyntaxKind::Block | SyntaxKind::Newline))
            .filter_map(folio_papyrus::SyntaxElement::into_token)
            .filter(|token| token.kind() == SyntaxKind::Ident)
    };
    match node.kind() {
        SyntaxKind::ScriptDecl | SyntaxKind::VariableDecl | SyntaxKind::PropertyDecl => {
            let ty = node
                .children()
                .find(|child| child.kind() == SyntaxKind::TypeRef);
            ty.iter()
                .map(folio_papyrus::type_text)
                .chain(
                    words()
                        .filter(|token| token_range(token).start >= selection.end)
                        .map(|token| token.text().to_owned()),
                )
                .collect::<Vec<_>>()
                .join(" ")
        },
        SyntaxKind::StateDecl => words()
            .take_while(|token| token_range(token).end <= selection.start)
            .map(|token| token.text().to_owned())
            .collect::<Vec<_>>()
            .join(" "),
        _ => declaration_header(node),
    }
}

fn node_symbol(node: &SyntaxNode) -> Option<DocumentSymbol> {
    use outline_kind as kind;
    let (mut kind, keyword) = match node.kind() {
        SyntaxKind::ScriptDecl => (kind::CLASS, "scriptname"),
        SyntaxKind::StateDecl => (kind::NAMESPACE, "state"),
        SyntaxKind::FunctionDecl => (kind::METHOD, "function"),
        SyntaxKind::EventDecl => (kind::EVENT, "event"),
        SyntaxKind::PropertyDecl => (kind::PROPERTY, "property"),
        SyntaxKind::VariableDecl => (kind::FIELD, ""),
        _ => return None,
    };
    let (name, selection_range) = declaration_name(node, keyword)?;
    if let Some(function) = FunctionAst::cast(node.clone())
        && function.modifiers().iter().any(|flag| flag == "global")
    {
        kind = kind::FUNCTION;
    }
    let detail = outline_detail(node, selection_range);
    // Only direct block children are declarations. Traversing descendant blocks
    // would also add local variables from methods and accessors to the outline.
    let children =
        if node.kind() == SyntaxKind::StateDecl || node.kind() == SyntaxKind::PropertyDecl {
            node.children()
                .filter(|child| child.kind() == SyntaxKind::Block)
                .flat_map(|block| block.children())
                .filter_map(|child| node_symbol(&child))
                .collect()
        } else {
            Vec::new()
        };
    Some(DocumentSymbol {
        name,
        detail,
        kind,
        range: node_range(node),
        selection_range,
        children,
    })
}

/// Returns an outline for an open buffer while the project is still loading.
pub fn syntax_outline(text: &str, language: folio_profiles::SourceLanguage) -> Vec<DocumentSymbol> {
    match language {
        folio_profiles::SourceLanguage::Papyrus(dialect) => {
            outline(&folio_papyrus::parse(text, dialect).syntax())
        },
        folio_profiles::SourceLanguage::Reed => crate::reed::outline(&folio_reed::parse(text)),
    }
}

/// A ready project uses the same syntax-only outline, backed by its existing parse.
pub fn document_symbols(view: &IdeSnapshot, file: FileId) -> &[DocumentSymbol] {
    view.outline_ref(file)
        .map_or(&[], |outline| outline.symbols.as_slice())
}

pub(crate) fn outline(syntax: &SyntaxNode) -> Vec<DocumentSymbol> {
    let mut symbols = syntax
        .children()
        .filter_map(|node| node_symbol(&node))
        .collect::<Vec<_>>();
    if let Some(index) = symbols
        .iter()
        .position(|item| item.kind == outline_kind::CLASS)
    {
        let mut root = symbols.remove(index);
        root.range = node_range(syntax);
        root.children = symbols;
        vec![root]
    } else {
        symbols
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignatureInfo {
    pub type_info: Option<crate::TypeInfo>,
    pub label: String,
    pub parameters: Vec<String>,
    pub active_parameter: usize,
    pub documentation: Option<String>,
    pub symbol: Option<Symbol>,
}

/// A receiver used as argument zero belongs to the callee spelling. Its slot
/// remains part of the original signature, outside the edited argument list.
pub(crate) fn extension_call(body: &Body, fact: &ExpressionFact) -> bool {
    let ExpressionKind::Call {
        callee,
        target: Some(target),
        arguments,
        ..
    } = &fact.kind
    else {
        return false;
    };
    matches!(target.dispatch, Dispatch::Global { .. })
        && matches!(body[*callee].kind, ExpressionKind::Member { owner, .. }
            if arguments.first().is_some_and(|a| a.value == owner))
}

/// Compiler-inserted SDK calls have a zero-length callee span.
/// Only calls with a spelled callee have arguments the user can edit.
pub(crate) fn source_call(body: &Body, fact: &ExpressionFact) -> bool {
    let ExpressionKind::Call { callee, .. } = fact.kind else {
        return false;
    };
    let range = body[callee].span.range;
    range.start < range.end
}

mod signatures;

pub use signatures::signature_help;

#[cfg(test)]
mod tests;
