//! Outline labels come from source syntax so an open buffer and a cached file agree.
use folio_reed::{
    BindingKind, Body, Expr, ExprKind, FragmentKind, Function, Member, MemberKind, Name, Parse,
    TypeRef,
};
use folio_source::TextRange;

use crate::{DocumentSymbol, symbols::outline_kind as kind};

fn item(
    name: &Name,
    range: TextRange,
    kind: u32,
    detail: String,
    children: Vec<DocumentSymbol>,
) -> DocumentSymbol {
    DocumentSymbol {
        name: name.text.clone(),
        selection_range: name.range,
        range,
        detail,
        kind,
        children,
    }
}

fn type_label(ty: &TypeRef) -> String {
    let mut label = ty.name.text.clone();
    if ty.array {
        label.push_str("[]");
    }
    if ty.nullable {
        label.push('?');
    }
    label
}

/// Keep short literal defaults, without printing arbitrary initializer expressions.
fn value_label(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Literal(text) if text.len() <= 32 => text.clone(),
        ExprKind::Unary { op, operand } if op == "-" => format!("-{}", value_label(operand)),
        _ => "…".into(),
    }
}

fn signature(function: &Function) -> String {
    let parameters = function
        .parameters
        .iter()
        .map(|p| {
            let mut label = p.name.text.clone();
            if let Some(ty) = &p.ty {
                label.push_str(": ");
                label.push_str(&type_label(ty));
            }
            if let Some(default) = &p.default {
                label.push_str(" = ");
                label.push_str(&value_label(default));
            }
            label
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut label = format!("({parameters})");
    if let Some(result) = &function.return_type {
        label.push_str(": ");
        label.push_str(&type_label(result));
    }
    if let Body::EventName(name) = &function.body {
        label.push_str(" = ");
        label.push_str(&value_label(name));
    }
    label
}

fn members(items: &[Member], module: bool) -> Vec<DocumentSymbol> {
    items
        .iter()
        .filter(|m| !m.name.text.is_empty())
        .map(|m| {
            let (kind, detail, children) = match &m.kind {
                MemberKind::Function(function) => {
                    let kind = if module || m.modifiers.has("global") {
                        kind::FUNCTION
                    } else {
                        kind::METHOD
                    };
                    (kind, signature(function), vec![])
                },
                MemberKind::Event(event) => (kind::EVENT, signature(event), vec![]),
                MemberKind::State(items) => {
                    let detail = if m.modifiers.has("auto") {
                        "auto state"
                    } else {
                        "state"
                    };
                    (kind::NAMESPACE, detail.into(), members(items, false))
                },
                MemberKind::Enum {
                    flags,
                    base,
                    variants,
                } => (
                    kind::ENUM,
                    format!(
                        "{}: {}",
                        if *flags { "flags" } else { "enum" },
                        type_label(base)
                    ),
                    variants
                        .iter()
                        .filter(|variant| !variant.name.text.is_empty())
                        .map(|variant| {
                            let range = TextRange {
                                start: variant.name.range.start,
                                end: variant.value.range.end,
                            };
                            let value = value_label(&variant.value);
                            item(
                                &variant.name,
                                range,
                                kind::ENUM_MEMBER,
                                format!("= {value}"),
                                vec![],
                            )
                        })
                        .collect(),
                ),
                MemberKind::Form { ty, .. } => {
                    let mut label = type_label(ty);
                    if !ty.nullable {
                        label.push('?');
                    }
                    (kind::CONSTANT, format!("form {label}"), vec![])
                },
                MemberKind::Property(property) => {
                    let ty = type_label(&property.ty);
                    let children = property
                        .accessors
                        .iter()
                        .map(|a| {
                            let detail = if a.name.text == "get" {
                                ty.clone()
                            } else if let Some(parameter) = &a.parameter {
                                format!("({}: {ty})", parameter.text)
                            } else {
                                format!("({ty})")
                            };
                            item(&a.name, a.range, kind::METHOD, detail, vec![])
                        })
                        .collect();
                    (kind::PROPERTY, ty, children)
                },
                MemberKind::Binding(binding) => {
                    let (kind, keyword) = match binding.kind {
                        BindingKind::Const => (kind::CONSTANT, "const"),
                        BindingKind::Let => (kind::FIELD, "let"),
                        BindingKind::Var => (kind::FIELD, "var"),
                    };
                    let mut detail = keyword.to_owned();
                    if let Some(ty) = &binding.ty {
                        detail.push_str(": ");
                        detail.push_str(&type_label(ty));
                    }
                    if binding.kind == BindingKind::Const
                        && let Some(value) = &binding.initializer
                    {
                        detail.push_str(" = ");
                        detail.push_str(&value_label(value));
                    }
                    (kind, detail, vec![])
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
            let (kind, mut detail) = match fragment.kind {
                FragmentKind::Script => (kind::CLASS, "script".to_owned()),
                FragmentKind::Impl => (kind::NAMESPACE, "impl".to_owned()),
                FragmentKind::Module => (kind::MODULE, "module".to_owned()),
            };
            if let Some(parent) = &fragment.parent {
                detail.push_str(": ");
                detail.push_str(&parent.text);
            }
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
