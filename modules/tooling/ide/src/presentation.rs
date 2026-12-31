//! Source and portable declarations share one presentation and virtual source format.
use std::fmt::Write;

use folio_format_declarations::{Member, MemberData, Parameter, PropertyAccess};
use folio_hir::{ParameterDefault, SourceLanguage, Symbol, Type};
use folio_papyrus::{PapyrusDialect, SyntaxKind};
use folio_source::TextRange;

use crate::{DeclarationDocument, Hover, IdeSnapshot, symbols};

pub fn hover_symbol(view: &IdeSnapshot, symbol: &Symbol) -> Option<Hover> {
    if let Symbol::Intrinsic { name } = symbol {
        return intrinsic_hover(name, None);
    }
    hover_at_definition(view, symbol, None)
}

pub(crate) fn intrinsic_hover(
    name: &str,
    receiver: Option<(&Type, SourceLanguage)>,
) -> Option<Hover> {
    let language = receiver.map_or_else(SourceLanguage::default, |(_, language)| language);
    intrinsic_in(name, receiver.map(|(ty, _)| ty), language)
}

/// Render a parameter when the declaration has no complete source spelling.
pub(crate) fn typed_parameter(
    name: &str,
    ty: &Type,
    default: &ParameterDefault,
    language: SourceLanguage,
) -> String {
    let value = default
        .literal()
        .map_or(String::new(), |value| format!(" = {value}"));
    let ty = crate::display_type(ty);
    match language {
        SourceLanguage::Reed => format!("{name}: {ty}{value}"),
        SourceLanguage::Papyrus(_) => format!("{ty} {name}{value}"),
    }
}

pub(crate) fn intrinsic_in(
    name: &str,
    receiver: Option<&Type>,
    language: SourceLanguage,
) -> Option<Hover> {
    let signature = folio_analysis::intrinsic_signature(name, receiver.map(|ty| (ty, language)))?;
    let parameters = signature
        .parameters
        .iter()
        .map(|(name, ty, default)| typed_parameter(name, ty, default, language))
        .collect::<Vec<_>>()
        .join(", ");
    let ty = crate::display_type(&signature.result);
    let returns = signature.result != Type::Void;
    let name = &signature.name;
    let declaration = match (language, signature.callable) {
        (SourceLanguage::Reed, true) if returns => format!("fn {name}({parameters}): {ty}"),
        (SourceLanguage::Reed, true) => format!("fn {name}({parameters})"),
        (SourceLanguage::Reed, false) => format!("property {name}: {ty}"),
        (SourceLanguage::Papyrus(_), true) if returns => {
            format!("{ty} Function {name}({parameters})")
        },
        (SourceLanguage::Papyrus(_), true) => format!("Function {name}({parameters})"),
        (SourceLanguage::Papyrus(_), false) => format!("{ty} Property {name}"),
    };
    Some(Hover {
        source: language,
        type_info: None,
        declaration,
        documentation: None,
        language: None,
        details: vec![if signature.callable {
            "Compiler intrinsic".into()
        } else {
            "Read-only array length".into()
        }],
        symbol: Some(Symbol::Intrinsic {
            name: signature.name,
        }),
        span: None,
        owner_script: None,
    })
}

pub(crate) fn intrinsic_call_member(
    callee: &folio_hir::ExpressionFact,
    receiver: Option<(&Type, SourceLanguage)>,
) -> Option<folio_hir::MemberFact> {
    let Symbol::Intrinsic { name } = &callee.binding.as_ref()?.symbol else {
        return None;
    };
    let signature = folio_analysis::intrinsic_signature(name, receiver)?;
    let span = callee.span;
    Some(folio_hir::MemberFact {
        symbol: Symbol::Intrinsic {
            name: signature.name,
        },
        kind: folio_hir::MemberKind::Function {
            event: false,
            global: false,
            native: false,
        },
        ty: signature.result,
        parameters: signature
            .parameters
            .into_iter()
            .map(|(name, ty, default)| folio_hir::ParameterFact {
                name,
                ty,
                default,
                span,
            })
            .collect(),
        flags: Vec::new(),
        initial_literal: None,
        span,
    })
}

pub(crate) fn hover_at_definition(
    view: &IdeSnapshot,
    symbol: &Symbol,
    definition: Option<folio_source::SourceSpan>,
) -> Option<Hover> {
    if let Symbol::Intrinsic { name } = symbol {
        return intrinsic_hover(name, None);
    }
    let owner = symbols::owner_script(symbol);
    let at = definition.or_else(|| view.definitions(symbol)?.first().copied());
    if let Some(at) = at {
        return source_hover(view, symbol, at, owner);
    }
    let mut details = Vec::new();
    let (declaration, documentation) =
        if let Symbol::Script(name) | Symbol::SelfReceiver { script: name } = symbol {
            let external = view.analysis.external_script(name)?;
            (script_header(external), external.documentation.clone())
        } else if let Symbol::State { script, name } = symbol {
            let state = view
                .analysis
                .external_script(script)?
                .states
                .iter()
                .find(|s| &s.name == name)?;
            (
                format!("{}State {name}", if state.auto { "Auto " } else { "" }),
                state.documentation.clone(),
            )
        } else if let Symbol::Parameter { owner, name } = symbol {
            let member = external_member(view, owner)?;
            let parameter = member
                .parameters()
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(name))?;
            details.push(format!("Parameter of {}", member.name));
            sdk_contract(&mut details, member);
            (external_parameter(parameter), None)
        } else {
            let member = external_member(view, symbol)?;
            sdk_contract(&mut details, member);
            if matches!(member.data, MemberData::UnknownCallable { .. }) {
                details.push("Callable kind was not recoverable from PEX".into());
            }
            let unknown = member
                .parameters()
                .iter()
                .filter(|parameter| {
                    matches!(
                        parameter.default,
                        folio_format_declarations::ParameterDefault::Unknown
                    )
                })
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>();
            if !unknown.is_empty() {
                details.push(format!(
                    "Defaults not recoverable from PEX: {}",
                    unknown.join(", ")
                ));
            }
            (member_declaration(member), member.documentation.clone())
        };
    Some(Hover {
        source: SourceLanguage::default(),
        type_info: None,
        symbol: Some(symbol.clone()),
        declaration,
        documentation,
        language: None,
        details,
        span: None,
        owner_script: owner,
    })
}

fn sdk_contract(details: &mut Vec<String>, member: &Member) {
    let Some(contract) = member.nullability.as_deref() else {
        return;
    };
    details.push(format!(
        "SDK contract from {} ({})",
        contract.source, contract.version
    ));
    let mut describe = |label: &str, slot: &folio_format_declarations::ReferenceNullability| {
        if let Some(nullable) = slot.nullable {
            let kind = if nullable {
                "may be None"
            } else {
                "must be present"
            };
            details.push(format!("{label} {kind}"));
        }
        if let Some(nullable) = slot.element_nullable {
            let kind = if nullable {
                "may contain None"
            } else {
                "are non-null at the SDK boundary"
            };
            details.push(format!(
                "{label} elements {kind}. Reed treats mutable object slots as nullable."
            ));
        }
    };
    if let Some(result) = &contract.result {
        describe("Result", result);
    }
    for (name, value) in &contract.parameters {
        describe(name, value);
    }
    if !member.is_global() {
        details.push(
            "Reed keeps override inputs and dynamically dispatched reference results nullable."
                .into(),
        );
    }
}

/// Present a source declaration using its precise bound definition.
fn source_hover(
    view: &IdeSnapshot,
    symbol: &Symbol,
    at: folio_source::SourceSpan,
    owner: Option<String>,
) -> Option<Hover> {
    if view.is_cancelled() {
        return None;
    }
    let file = at.file;
    if let Some(parse) = view.analysis.reed_parse(file) {
        return crate::reed::source_hover(view, &parse, at, symbol);
    }
    let parse = view.analysis.parse(file)?;
    let token = crate::language_help::token_at(&parse.syntax(), at.range.start)?;
    let node = token
        .parent()?
        .ancestors()
        .filter(|node| {
            matches!(
                node.kind(),
                SyntaxKind::ScriptDecl
                    | SyntaxKind::StateDecl
                    | SyntaxKind::FunctionDecl
                    | SyntaxKind::EventDecl
                    | SyntaxKind::PropertyDecl
                    | SyntaxKind::VariableDecl
                    | SyntaxKind::Parameter
            )
        })
        .find(|node| at.range.end <= usize::from(node.text_range().end()))?;
    let declaration = folio_papyrus::declaration_header(&node);
    let documentation = folio_papyrus::declaration_documentation(&node);
    let details = match symbol {
        Symbol::Local { .. } => vec!["Local variable".into()],
        Symbol::Parameter { .. } => vec!["Parameter".into()],
        _ => Vec::new(),
    };
    Some(Hover {
        source: SourceLanguage::Papyrus(parse.dialect),
        type_info: None,
        symbol: Some(symbol.clone()),
        declaration,
        documentation,
        language: None,
        details,
        span: Some(at),
        owner_script: owner,
    })
}

pub(crate) fn external_member<'a>(view: &'a IdeSnapshot, symbol: &Symbol) -> Option<&'a Member> {
    let owner = symbols::owner_script(symbol)?;
    let script = view.analysis.external_script(&owner)?;
    let (members, namespace, name) = match symbol {
        Symbol::Member {
            namespace, name, ..
        } => (&script.members, *namespace, name),
        Symbol::StateMember { state, name, .. } => {
            let selected = script
                .states
                .iter()
                .find(|item| item.name.eq_ignore_ascii_case(state))?;
            (
                &selected.members,
                folio_hir::MemberNamespace::Callable,
                name,
            )
        },
        _ => return None,
    };
    members.iter().find(|member| {
        member.kind().namespace() == namespace && member.name.eq_ignore_ascii_case(name)
    })
}

/// Formatting into a String is infallible; keep that invariant at one boundary.
fn append_format(text: &mut String, args: std::fmt::Arguments<'_>) {
    text.write_fmt(args).expect("writing to String cannot fail");
}

fn script_header(script: &folio_format_declarations::Script) -> String {
    let mut header = format!("Scriptname {}", script.name);
    if let Some(parent) = &script.parent {
        append_format(&mut header, format_args!(" Extends {parent}"));
    }
    if script.is_native {
        header.push_str(" Native");
    }
    for flag in &script.flags {
        if flag.eq_ignore_ascii_case("native") {
            continue;
        }
        header.push(' ');
        header.push_str(flag);
    }
    header
}

/// Unknown defaults belong in editor signatures. Read-only PSC documents
/// use an adjacent comment so the header still parses as source.
#[derive(Clone, Copy)]
enum HeaderFormat {
    Signature,
    Document,
}

pub(crate) fn external_parameter(parameter: &Parameter) -> String {
    parameter_text(parameter, HeaderFormat::Signature)
}

fn parameter_text(parameter: &Parameter, format: HeaderFormat) -> String {
    use folio_format_declarations::ParameterDefault as DefaultValue;
    let mut text = format!("{} {}", parameter.ty, parameter.name);
    match &parameter.default {
        DefaultValue::Literal(value) => append_format(&mut text, format_args!(" = {value}")),
        DefaultValue::Unknown if matches!(format, HeaderFormat::Signature) => text.push_str(" = ?"),
        _ => {},
    }
    text
}

fn member_header(member: &Member, format: HeaderFormat) -> (String, Vec<TextRange>) {
    let mut parameter_ranges = Vec::new();
    let mut header = match &member.data {
        MemberData::Function { return_type, .. } => format!(
            "{}Function {}(",
            return_type
                .as_ref()
                .map_or(String::new(), |ty| format!("{ty} ")),
            member.name
        ),
        MemberData::UnknownCallable { return_type, .. } => format!(
            "{}Callable {}(",
            return_type
                .as_ref()
                .map_or(String::new(), |ty| format!("{ty} ")),
            member.name
        ),
        MemberData::Event { .. } => format!("Event {}(", member.name),
        MemberData::Variable {
            ty,
            initial_literal,
        } => format!(
            "{ty} {}{}",
            member.name,
            initial_literal
                .as_ref()
                .map_or(String::new(), |value| format!(" = {value}"))
        ),
        MemberData::Property {
            ty,
            access,
            initial_literal,
        } => {
            let auto = match access {
                PropertyAccess::Auto => " Auto",
                PropertyAccess::AutoReadOnly => " AutoReadOnly",
                PropertyAccess::Manual { .. } => "",
            };
            format!(
                "{ty} Property {}{}{auto}",
                member.name,
                initial_literal
                    .as_ref()
                    .map_or(String::new(), |value| format!(" = {value}"))
            )
        },
    };
    if matches!(
        member.data,
        MemberData::Function { .. } | MemberData::Event { .. } | MemberData::UnknownCallable { .. }
    ) {
        for (index, parameter) in member.parameters().iter().enumerate() {
            if index > 0 {
                header.push_str(", ");
            }
            let start = header.len() + parameter.ty.len() + 1;
            parameter_ranges.push(TextRange {
                start,
                end: start + parameter.name.len(),
            });
            header.push_str(&parameter_text(parameter, format));
        }
        header.push(')');
    }
    if member.is_global() {
        header.push_str(" Global");
    }
    if member.is_native() {
        header.push_str(" Native");
    }
    for flag in &member.flags {
        if ["global", "native", "auto", "autoreadonly"]
            .iter()
            .any(|word| flag.eq_ignore_ascii_case(word))
        {
            continue;
        }
        header.push(' ');
        header.push_str(flag);
    }
    (header, parameter_ranges)
}

fn member_declaration(member: &Member) -> String {
    let (mut declaration, _) = member_header(member, HeaderFormat::Signature);
    if let MemberData::Property {
        ty,
        access: PropertyAccess::Manual { readable, writable },
        ..
    } = &member.data
    {
        if *readable {
            append_format(
                &mut declaration,
                format_args!("\n    {ty} Function Get()\n    EndFunction"),
            );
        }
        if *writable {
            append_format(
                &mut declaration,
                format_args!("\n    Function Set({ty} value)\n    EndFunction"),
            );
        }
        declaration.push_str("\nEndProperty");
    }
    declaration
}

/// Render only recovered API facts; the virtual document contains no invented bodies.
pub(crate) fn render_document(
    script: &folio_format_declarations::Script,
    dialect: PapyrusDialect,
) -> DeclarationDocument {
    let mut declarations = vec![(
        Symbol::Script(script.name.clone()),
        TextRange {
            start: 11,
            end: 11 + script.name.len(),
        },
    )];
    let mut text = script_header(script);
    text.push('\n');
    append_documentation(&mut text, script.documentation.as_deref());
    text.push('\n');
    for import in &script.imports {
        append_format(&mut text, format_args!("Import {import}\n"));
    }
    for item in &script.members {
        append_member(
            &mut text,
            item,
            &Symbol::Member {
                namespace: item.kind().namespace(),
                script: script.name.clone(),
                name: item.name.clone(),
            },
            &mut declarations,
        );
    }
    for state in &script.states {
        if state.auto {
            text.push_str("Auto ");
        }
        text.push_str("State ");
        let start = text.len();
        text.push_str(&state.name);
        declarations.push((
            Symbol::State {
                script: script.name.clone(),
                name: state.name.clone(),
            },
            TextRange {
                start,
                end: text.len(),
            },
        ));
        text.push('\n');
        append_documentation(&mut text, state.documentation.as_deref());
        for item in &state.members {
            append_member(
                &mut text,
                item,
                &Symbol::StateMember {
                    script: script.name.clone(),
                    state: state.name.clone(),
                    name: item.name.clone(),
                },
                &mut declarations,
            );
        }
        text.push_str("EndState\n\n");
    }
    DeclarationDocument::new(text.into(), declarations, dialect)
}

fn append_documentation(text: &mut String, documentation: Option<&str>) {
    if let Some(doc) = documentation {
        text.push_str("{\n");
        text.push_str(doc);
        text.push_str("\n}\n");
    }
}

fn append_member(
    text: &mut String,
    item: &Member,
    symbol: &Symbol,
    declarations: &mut Vec<(Symbol, TextRange)>,
) {
    let (header, parameters) = member_header(item, HeaderFormat::Document);
    let prefix = match &item.data {
        MemberData::Variable { ty, .. } => ty.len() + 1,
        MemberData::Property { ty, .. } => ty.len() + 10,
        _ => {
            header
                .find(&format!(" {}(", item.name))
                .expect("callable header contains its name")
                + 1
        },
    };
    if matches!(item.data, MemberData::UnknownCallable { .. }) {
        text.push_str("; ");
    }
    let offset = text.len();
    let start = offset + prefix;
    declarations.push((
        symbol.clone(),
        TextRange {
            start,
            end: start + item.name.len(),
        },
    ));
    for (parameter, range) in item.parameters().iter().zip(parameters) {
        declarations.push((
            Symbol::Parameter {
                owner: Box::new(symbol.clone()),
                name: parameter.name.clone(),
            },
            TextRange {
                start: offset + range.start,
                end: offset + range.end,
            },
        ));
    }
    text.push_str(&header);
    text.push('\n');
    if matches!(item.data, MemberData::UnknownCallable { .. }) {
        text.push_str("; Callable kind is unknown in this PEX API.\n");
    }
    for parameter in item.parameters().iter().filter(|parameter| {
        matches!(
            parameter.default,
            folio_format_declarations::ParameterDefault::Unknown
        )
    }) {
        append_format(
            text,
            format_args!(
                "; Default for {} is unknown in this PEX API.\n",
                parameter.name
            ),
        );
    }
    append_documentation(text, item.documentation.as_deref());
    match &item.data {
        MemberData::Function { native: false, .. } => text.push_str("EndFunction\n"),
        MemberData::Event { native: false, .. } => text.push_str("EndEvent\n"),
        MemberData::Property {
            ty,
            access: PropertyAccess::Manual { readable, writable },
            ..
        } => {
            if *readable {
                append_format(
                    text,
                    format_args!("    {ty} Function Get()\n    EndFunction\n"),
                );
            }
            if *writable {
                append_format(
                    text,
                    format_args!("    Function Set({ty} value)\n    EndFunction\n"),
                );
            }
            text.push_str("EndProperty\n");
        },
        _ => {},
    }
    text.push('\n');
}

#[cfg(test)]
mod tests;
