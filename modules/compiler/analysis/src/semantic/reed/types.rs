//! Reed checks nullability before applying the conversions available on Skyrim.
use super::{Facts, FileId, Import, Scope, Symbol, Type, World, ast, nullable, span};

pub(super) fn base(ty: &Type) -> &Type {
    match ty {
        Type::Nullable(inner) => inner,
        other => other,
    }
}

pub(super) fn foreign(ty: &Type) -> Type { nullable(ty.clone()) }

pub(super) fn display(ty: &Type) -> String {
    match ty {
        Type::Nullable(inner) => format!("{}?", display(inner)),
        Type::Script(name) | Type::Enum { name, .. } => name.clone(),
        Type::Array(element) => format!("{}[]", display(element)),
        Type::None => "none".into(),
        Type::Error => "<unresolved>".into(),
        _ => format!("{ty:?}"),
    }
}

pub(super) fn check_type(
    world: &World,
    scope: &Scope,
    file: FileId,
    node: &ast::TypeRef,
    facts: &mut Facts,
) -> Type {
    let at = span(file, node.name.range);
    let mut ty = match node.name.text.as_str() {
        "Int" => Type::Int,
        "Bool" => Type::Bool,
        "Float" => Type::Float,
        "String" => Type::String,
        text => {
            if let Some(entry) = world
                .value(scope, None, text)
                .filter(|e| matches!(e.symbol, Symbol::Enum { .. }))
            {
                if !entry.visible(&scope.owner) {
                    facts.conflict(
                        at,
                        "reed.inaccessible-member",
                        "this enumeration is private",
                        entry.info.definition,
                    );
                }
                facts.reference(at, &entry);
                entry.info.ty
            } else {
                let name = match scope.imports.ordinary.get(text) {
                    Some(Import::Owner(owner)) => owner,
                    _ => text,
                };
                let Some(script) = world.exact_script(name) else {
                    facts.error(
                        at,
                        "reed.unknown-type",
                        format!("unknown type {name} (spelling is case-sensitive)"),
                    );
                    return Type::Error;
                };
                let ty = Type::Script(script.name.clone());
                facts.record(
                    at,
                    Symbol::Script(script.name.clone()),
                    ty.clone(),
                    script.definition,
                    false,
                );
                ty
            }
        },
    };
    if node.array {
        ty = Type::Array(Box::new(ty));
    }
    if node.nullable {
        if !matches!(ty, Type::Script(_) | Type::Array(_)) {
            facts.error(
                span(file, node.range),
                "reed.nullable-value",
                "only script references and arrays can hold none on Skyrim",
            );
            return Type::Error;
        }
        ty = nullable(ty);
    }
    ty
}

pub(super) fn assignable(world: &World, from: &Type, to: &Type) -> bool {
    match (from, to) {
        (Type::Error | Type::Never, _)
        | (_, Type::Error)
        | (Type::None, Type::Nullable(_))
        | (Type::Enum { .. }, Type::Int) => true,
        (Type::Nullable(inner), Type::Nullable(expected)) => {
            super::super::assignable(world, inner, expected)
        },
        (Type::Nullable(_) | Type::None, _) => false,
        (_, Type::Nullable(inner)) => super::super::assignable(world, from, inner),
        _ => super::super::assignable(world, from, to),
    }
}

pub(super) fn castable(world: &World, from: &Type, to: &Type) -> bool {
    matches!(
        (from, to),
        (Type::Enum { .. }, Type::Int | Type::String) | (Type::Int, Type::Enum { flags: true, .. })
    ) || super::super::castable(world, from, to)
}

/// Choose a join type independently of which branch was written first.
pub(super) fn common(world: &World, a: &Type, b: &Type) -> Option<Type> {
    if matches!(a, Type::Error) || matches!(b, Type::Error) {
        return Some(Type::Error);
    }
    if a == b || matches!(b, Type::Never) {
        return Some(a.clone());
    }
    if matches!(a, Type::Never) {
        return Some(b.clone());
    }
    if assignable(world, a, b) {
        return Some(b.clone());
    }
    if assignable(world, b, a) {
        return Some(a.clone());
    }
    if a == &Type::None && matches!(b, Type::Script(_) | Type::Array(_)) {
        return Some(nullable(b.clone()));
    }
    if b == &Type::None && matches!(a, Type::Script(_) | Type::Array(_)) {
        return Some(nullable(a.clone()));
    }
    if let (Type::Script(left), Type::Script(_)) = (base(a), base(b)) {
        let allow_none = matches!(a, Type::Nullable(_)) || matches!(b, Type::Nullable(_));
        for ancestor in super::super::world::lineage(world, left) {
            let ty = Type::Script(ancestor.name.clone());
            if assignable(world, base(b), &ty) {
                return Some(if allow_none { nullable(ty) } else { ty });
            }
        }
    }
    None
}
