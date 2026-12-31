//! External and source script model, lookup, and type relations.
use folio_hir::ReceiverKind;

use super::{
    BTreeMap, BTreeSet, Declaration, Diagnostic, ExternalScript, FileId, MemberInfo, MemberKind,
    PapyrusDialect, ParameterDefault, PropertyForm, ScriptInfo, Severity, SyntaxKind, SyntaxNode,
    Type, World, key, span, token_span,
};

pub(super) fn script_from_external(
    external: &ExternalScript,
    dialect: PapyrusDialect,
) -> ScriptInfo {
    let collect = |items: &[folio_format_declarations::Member]| {
        items
            .iter()
            .map(|member| (key(&member.name), member_from_external(member, dialect)))
            .collect::<BTreeMap<_, _>>()
    };
    let mut members = super::MemberTable::default();
    for item in &external.members {
        members.insert(key(&item.name), member_from_external(item, dialect));
    }
    let states = external
        .states
        .iter()
        .map(|state| (key(&state.name), collect(&state.members)))
        .collect();
    ScriptInfo {
        dialect,
        name: external.name.clone(),
        parent: external.parent.clone(),
        definition: None,
        members,
        state_names: external
            .states
            .iter()
            .map(|state| (state.name.clone(), None))
            .collect(),
        nullability: external
            .members
            .iter()
            .filter_map(|member| {
                member
                    .checked_nullability(dialect)
                    .map(|value| (member.name.clone(), value.clone()))
            })
            .collect(),
        states,
    }
}

/// Check retained external constants before member lookup discards storage details.
/// Missing values remain unknown, including PEX-derived `AutoReadOnly` properties.
pub(super) fn validate_external_initializers(
    external: &ExternalScript,
    dialect: PapyrusDialect,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for member in &external.members {
        let (Some(literal), Some(ty)) = (member.initial_literal(), member.ty()) else {
            continue;
        };
        if !folio_papyrus::constant_literal_matches_type(literal, ty, dialect) {
            tracing::debug!(script = %external.name, member = %member.name, declared_type = %ty, "rejected external member initializer");
            diagnostics.push(Diagnostic::new(
                "semantic.initializer-type",
                Severity::Error,
                format!(
                    "external {}.{} initializer is not a valid literal compatible with {ty}",
                    external.name, member.name
                ),
            ));
        }
    }
}

fn member_from_external(
    member: &folio_format_declarations::Member,
    dialect: PapyrusDialect,
) -> MemberInfo {
    MemberInfo {
        name: member.name.clone(),
        ty: member
            .ty()
            .map_or(Type::Void, |text| Type::from_spelling(text, dialect)),
        kind: member.kind(),
        parameters: member
            .parameters()
            .iter()
            .map(|parameter| {
                (
                    parameter.name.clone(),
                    Type::from_spelling(&parameter.ty, dialect),
                    match &parameter.default {
                        folio_format_declarations::ParameterDefault::Required => {
                            ParameterDefault::Required
                        },
                        folio_format_declarations::ParameterDefault::Unknown => {
                            ParameterDefault::Unknown
                        },
                        folio_format_declarations::ParameterDefault::Literal(text) => {
                            ParameterDefault::Literal(folio_papyrus::constant_from_text(text))
                        },
                    },
                )
            })
            .collect(),
        global: member.is_global(),
        native: member.is_native(),
        property: if member.kind() != MemberKind::Property {
            PropertyForm::NotProperty
        } else if member.is_auto() {
            if member.is_read_only() {
                PropertyForm::AutoReadOnly
            } else {
                PropertyForm::Auto
            }
        } else {
            PropertyForm::Manual {
                readable: member.is_readable(),
                writable: member.is_writable(),
            }
        },
        definition: None,
    }
}

pub(super) fn member_from_source(
    file: FileId,
    node: &SyntaxNode,
    declaration: &Declaration,
    dialect: PapyrusDialect,
) -> Option<MemberInfo> {
    let source_parameters = |parameters: &[folio_papyrus::Parameter]| {
        parameters
            .iter()
            .map(|parameter| {
                (
                    parameter.name.clone(),
                    Type::from_spelling(&parameter.ty, dialect),
                    parameter
                        .default
                        .clone()
                        .map_or(ParameterDefault::Required, ParameterDefault::Literal),
                )
            })
            .collect::<Vec<_>>()
    };
    let (name, ty, kind, parameters, global) = match declaration {
        Declaration::Function {
            name,
            return_type,
            parameters,
            modifiers,
        } => (
            name,
            return_type
                .as_deref()
                .map_or(Type::Void, |text| Type::from_spelling(text, dialect)),
            MemberKind::Function,
            source_parameters(parameters),
            modifiers
                .iter()
                .any(|modifier| modifier.eq_ignore_ascii_case("global")),
        ),
        Declaration::Variable { name, ty, .. } => (
            name,
            Type::from_spelling(ty, dialect),
            MemberKind::Variable,
            Vec::new(),
            false,
        ),
        Declaration::Property { name, ty, .. } => (
            name,
            Type::from_spelling(ty, dialect),
            MemberKind::Property,
            Vec::new(),
            false,
        ),
        Declaration::Event {
            name, parameters, ..
        } => (
            name,
            Type::Void,
            MemberKind::Event,
            source_parameters(parameters),
            false,
        ),
        _ => return None,
    };
    let definition = node
        .children_with_tokens()
        .filter_map(rowan::NodeOrToken::into_token)
        .find(|token| token.kind() == SyntaxKind::Ident && token.text().eq_ignore_ascii_case(name))
        .map(|token| token_span(file, &token))
        .or_else(|| Some(span(file, node)));
    Some(MemberInfo {
        name: name.clone(),
        ty,
        kind,
        parameters,
        global,
        native: matches!(declaration, Declaration::Function{modifiers,..} | Declaration::Event{modifiers,..}
            if modifiers.iter().any(|flag|flag.eq_ignore_ascii_case("native"))),
        property: source_property(node, declaration),
        definition,
    })
}

fn source_property(node: &SyntaxNode, declaration: &Declaration) -> PropertyForm {
    match declaration {
        Declaration::Property { flags, .. } if flags.iter().any(|flag| flag == "autoreadonly") => {
            PropertyForm::AutoReadOnly
        },
        Declaration::Property { flags, .. } if flags.iter().any(|flag| flag == "auto") => {
            PropertyForm::Auto
        },
        Declaration::Property { .. } => {
            let mut readable = false;
            let mut writable = false;
            for name in node
                .children()
                .filter(|child| child.kind() == SyntaxKind::Block)
                .flat_map(|block| block.children())
                .filter(|child| child.kind() == SyntaxKind::FunctionDecl)
                .filter_map(|child| super::file::callable_name(&child))
            {
                readable |= name.eq_ignore_ascii_case("get");
                writable |= name.eq_ignore_ascii_case("set");
            }
            PropertyForm::Manual { readable, writable }
        },
        _ => PropertyForm::NotProperty,
    }
}

pub(super) fn known_type(world: &World, ty: &Type) -> bool {
    match ty {
        Type::Script(name) => world.scripts.contains_key(&key(name)),
        Type::Array(element) => {
            !matches!(**element, Type::Array(_) | Type::None | Type::Void)
                && known_type(world, element)
        },
        Type::Error | Type::None => false,
        _ => true,
    }
}

/// Search the receiving script first and stop at missing or cyclic parents.
pub(super) fn lineage<'a>(world: &'a World, script: &str) -> impl Iterator<Item = &'a ScriptInfo> {
    let mut current = Some(key(script));
    let mut visited = BTreeSet::new();
    std::iter::from_fn(move || {
        let owner = world.scripts.get(&current.take()?)?;
        if !visited.insert(&owner.name) {
            return None;
        }
        current = owner.parent.as_deref().map(key);
        Some(owner.as_ref())
    })
}

/// Look for accessible values before diagnosing a hidden field or a bare callable.
/// Fields accessed through another instance cannot shadow a public property.
pub(super) fn lookup_member<'a>(
    world: &'a World,
    script: &str,
    name: &str,
    receiver: Option<ReceiverKind>,
) -> Option<(&'a ScriptInfo, &'a MemberInfo)> {
    let name = key(name);
    let mut inaccessible = None;
    for owner in lineage(world, script) {
        let members = &owner.members;
        if matches!(receiver, None | Some(ReceiverKind::SelfRef))
            && let Some(field) = members.fields.get(&name)
        {
            return Some((owner, field));
        }
        if let Some(property) = members.properties.get(&name) {
            return Some((owner, property));
        }
        if inaccessible.is_none() {
            inaccessible = members.get(&name).map(|member| (owner, member));
        }
    }
    inaccessible
}

/// Calls prefer a callable with the same name as a property in external declaration sources.
pub(super) fn lookup_callable_member<'a>(
    world: &'a World,
    script: &str,
    name: &str,
) -> Option<(&'a ScriptInfo, &'a MemberInfo)> {
    callable_members(world, script, name).next()
}

fn callable_members<'a>(
    world: &'a World,
    script: &str,
    name: &str,
) -> impl Iterator<Item = (&'a ScriptInfo, &'a MemberInfo)> {
    let member_key = key(name);
    lineage(world, script).filter_map(move |owner| {
        owner
            .members
            .callables
            .get(&member_key)
            .map(|member| (owner, member))
    })
}

pub(super) fn lookup_state_member<'a>(
    world: &'a World,
    script: &str,
    state: &str,
    name: &str,
) -> Option<(&'a ScriptInfo, &'a MemberInfo)> {
    let owner = world.scripts.get(&key(script))?;
    let member = owner.states.get(&key(state))?.get(&key(name))?;
    Some((owner, member))
}

fn inherits(world: &World, subtype: &str, supertype: &str) -> bool {
    let mut current = Some(key(subtype));
    let mut visited = BTreeSet::new();
    while let Some(script_key) = current {
        if script_key == key(supertype) {
            return true;
        }
        if !visited.insert(script_key.clone()) {
            break;
        }
        current = world
            .scripts
            .get(&script_key)
            .and_then(|script| script.parent.as_ref())
            .map(|parent| key(parent));
    }
    false
}

pub(super) fn assignable(world: &World, actual: &Type, expected: &Type) -> bool {
    // Void describes a statement result. It supplies no value, even to another void call.
    if matches!(actual, Type::Void) || matches!(expected, Type::Void) {
        return false;
    }
    if actual.same_type(expected)
        || matches!(actual, Type::Error)
        || matches!(expected, Type::Error)
    {
        return true;
    }
    match (actual, expected) {
        (Type::Int, Type::Float) | (Type::None, Type::Script(_) | Type::Array(_)) => true,
        (Type::Script(child), Type::Script(parent)) => inherits(world, child, parent),
        _ => false,
    }
}

/// Bool coercion is valid in value contexts, but must not make `x == None`
/// legal for primitive values through the equality compatibility check.
pub(super) fn implicitly_convertible(world: &World, actual: &Type, expected: &Type) -> bool {
    assignable(world, actual, expected)
        || matches!(
            (actual, expected),
            (
                Type::Bool | Type::Int | Type::Float | Type::Script(_) | Type::Array(_),
                Type::String
            )
        )
        || matches!(
            (actual, expected),
            (
                Type::Int
                    | Type::Float
                    | Type::String
                    | Type::Script(_)
                    | Type::Array(_)
                    | Type::None,
                Type::Bool
            )
        )
}

pub(super) fn castable(world: &World, from: &Type, to: &Type) -> bool {
    if implicitly_convertible(world, from, to) || matches!(from, Type::Error) {
        return true;
    }
    matches!(
        (from, to),
        (Type::Float, Type::Int) | (Type::Bool | Type::String, Type::Int | Type::Float)
    ) || matches!((from, to), (Type::Script(child), Type::Script(parent)) if inherits(world, child, parent) || inherits(world, parent, child))
}
