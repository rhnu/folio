//! Constant evaluation is intentionally separate from runtime body execution.
//! It produces a checked target literal, never a new source expression.
use super::{
    super::{AnalysisCancelled, cancellation::checkpoint},
    Access, Constant, ConstantValue as Value, Entry, Facts, Import, MemberInfo, MemberKind,
    MemberNamespace, Part, Program, PropertyForm, Scope, SourceSpan, Symbol, Type, World,
    assignable, ast, check_type, display, internal, span,
};

/// A reference to a typed constant keeps its declared type even when the
/// stored literal is none. Other operations derive their own result type.
pub(super) struct Folded {
    pub value: Constant,
    pub ty: Type,
}

impl Folded {
    fn literal(value: Constant) -> Option<Self> {
        value.value()?;
        Some(Self {
            ty: Type::of_literal(&value),
            value,
        })
    }
}

pub(super) fn evaluate(
    expr: &ast::Expr,
    resolve: &mut impl FnMut(Option<&ast::Expr>, &ast::Name) -> Option<Folded>,
) -> Option<Folded> {
    use ast::ExprKind as E;
    let result = match &expr.kind {
        E::Literal(raw) => Constant::from(raw.as_str()),
        E::Name(name) => return resolve(None, name),
        E::Member {
            receiver,
            name,
            safe: false,
        } => return resolve(Some(receiver), name),
        E::Unary { op, operand } => {
            if op == "-"
                && let E::Literal(raw) = &operand.kind
            {
                let value = Constant::from(format!("-{raw}"));
                return Folded::literal(value);
            }
            let folded = evaluate(operand, resolve)?;
            if matches!(folded.ty, Type::Enum { .. }) {
                return None;
            }
            let inner = folded.value;
            match (op.as_str(), inner.value()?) {
                ("!", Value::Bool(v)) => Constant::from((!v).to_string()),
                ("-", Value::Int(v)) => Constant::from(v.checked_neg()?.to_string()),
                ("-", Value::FloatBits(v)) => float(-f32::from_bits(*v))?,
                ("+", Value::Int(_) | Value::FloatBits(_)) => inner,
                _ => return None,
            }
        },
        E::Binary {
            left, op, right, ..
        } => {
            let left = evaluate(left, resolve)?;
            let right = evaluate(right, resolve)?;
            if matches!(left.ty, Type::Enum { .. }) || matches!(right.ty, Type::Enum { .. }) {
                if left.ty != right.ty {
                    return None;
                }
                if matches!(left.ty, Type::Enum { flags: true, .. })
                    && matches!(op.as_str(), "|" | "&")
                {
                    return Some(Folded {
                        value: combine_flags(&left.value, op, &right.value)?,
                        ty: left.ty,
                    });
                }
                if !matches!(op.as_str(), "==" | "!=") {
                    return None;
                }
            }
            binary(left.value.value()?, op, right.value.value()?)?
        },
        _ => return None,
    };
    Folded::literal(result)
}

fn float(value: f32) -> Option<Constant> {
    if !value.is_finite() {
        return None;
    }
    let mut text = value.to_string();
    if !text.contains('.') {
        text.push_str(".0");
    }
    Some(Constant::from(text))
}

fn binary(left: &Value, op: &str, right: &Value) -> Option<Constant> {
    let boolean = |v: bool| Some(Constant::from(v.to_string()));
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => match op {
            "+" => Some(Constant::from(a.checked_add(*b)?.to_string())),
            "-" => Some(Constant::from(a.checked_sub(*b)?.to_string())),
            "*" => Some(Constant::from(a.checked_mul(*b)?.to_string())),
            "/" => Some(Constant::from(a.checked_div(*b)?.to_string())),
            "%" => Some(Constant::from(a.checked_rem(*b)?.to_string())),
            "<" => boolean(a < b),
            ">" => boolean(a > b),
            "<=" => boolean(a <= b),
            ">=" => boolean(a >= b),
            "==" => boolean(a == b),
            "!=" => boolean(a != b),
            _ => None,
        },
        (Value::Int(a), Value::FloatBits(_)) => {
            let value = float(a.to_string().parse().ok()?)?;
            binary(value.value()?, op, right)
        },
        (Value::FloatBits(_), Value::Int(b)) => {
            let value = float(b.to_string().parse().ok()?)?;
            binary(left, op, value.value()?)
        },
        (Value::FloatBits(a), Value::FloatBits(b)) => {
            let (a, b) = (f32::from_bits(*a), f32::from_bits(*b));
            match op {
                "+" => float(a + b),
                "-" => float(a - b),
                "*" => float(a * b),
                "/" => float(a / b),
                "<" => boolean(a < b),
                ">" => boolean(a > b),
                "<=" => boolean(a <= b),
                ">=" => boolean(a >= b),
                _ => None,
            }
        },
        (Value::Bool(a), Value::Bool(b)) => match op {
            "&&" => boolean(*a && *b),
            "||" => boolean(*a || *b),
            "==" => boolean(a == b),
            "!=" => boolean(a != b),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn combine_flags(left: &Constant, op: &str, right: &Constant) -> Option<Constant> {
    let (Value::Int(a), Value::Int(b)) = (left.value()?, right.value()?) else {
        return None;
    };
    let result = match op {
        "|" => a | b,
        "&" => a & b,
        _ => return None,
    };
    Some(Constant::from(result.to_string()))
}

/// Resolve both an imported type and a fully qualified Owner.Type with the
/// same visibility and binding rules in constant and executable expressions.
pub(super) fn enumeration(
    world: &World,
    scope: &Scope,
    facts: &mut Facts,
    receiver: &ast::Expr,
) -> Option<Entry> {
    let (owner, name) = match &receiver.kind {
        ast::ExprKind::Name(name) => (None, name),
        ast::ExprKind::Member {
            receiver,
            name,
            safe: false,
        } => {
            let ast::ExprKind::Name(owner) = &receiver.kind else {
                return None;
            };
            (Some(owner), name)
        },
        _ => return None,
    };
    let qualifier = owner.map(|q| match scope.imports.get(&q.text) {
        Some(Import::Owner(alias)) => alias,
        _ => &q.text,
    });
    let entry = world.value(scope, qualifier.map(String::as_str), &name.text)?;
    if !matches!(entry.symbol, Symbol::Enum { .. }) {
        return None;
    }
    if let (Some(q), Some(owner)) = (owner, qualifier) {
        let binding = world.owner(owner)?;
        facts.record(
            span(scope.span.file, q.range),
            binding.symbol,
            Type::Script(owner.clone()),
            binding.definition,
            false,
        );
    }
    facts.reference(span(scope.span.file, name.range), &entry);
    Some(entry)
}

pub(super) fn resolve(
    world: &World,
    scope: &Scope,
    facts: &mut Facts,
    qualifier: Option<&ast::Expr>,
    name: &ast::Name,
) -> Option<Folded> {
    let file = scope.span.file;
    let owner_name = if let Some(receiver) = qualifier {
        if let Some(enumeration) = enumeration(world, scope, facts, receiver) {
            let variant = world.variants(&enumeration.info.ty)?.get(&name.text)?;
            if !variant.visible(&scope.owner) {
                return None;
            }
            facts.reference(span(file, name.range), variant);
            return Some(Folded {
                value: variant.constant.clone()?,
                ty: enumeration.info.ty,
            });
        }
        let ast::ExprKind::Name(qualifier) = &receiver.kind else {
            return None;
        };
        let owner = match scope.imports.get(&qualifier.text) {
            Some(Import::Owner(owner)) => owner,
            _ => &qualifier.text,
        };
        let binding = world.owner(owner)?;
        facts.record(
            span(file, qualifier.range),
            binding.symbol,
            Type::Script(owner.clone()),
            binding.definition,
            false,
        );
        Some(owner.as_str())
    } else {
        None
    };
    let entry = world.value(scope, owner_name, &name.text)?;
    if !entry.visible(&scope.owner) {
        return None;
    }
    facts.reference(span(file, name.range), &entry);
    Some(Folded {
        value: entry.constant?,
        ty: entry.info.ty,
    })
}

fn folded(world: &World, scope: &Scope, facts: &mut Facts, expr: &ast::Expr) -> Option<Folded> {
    evaluate(expr, &mut |qualifier, name| {
        resolve(world, scope, facts, qualifier, name)
    })
}

pub(super) fn convert(
    world: &World,
    folded: Folded,
    ty: &Type,
    at: SourceSpan,
    facts: &mut Facts,
) -> Option<Constant> {
    let Folded { value, ty: found } = folded;
    if !assignable(world, &found, ty) {
        facts.error(
            at,
            "reed.constant-type",
            format!("expected {}, found {}", display(ty), display(&found)),
        );
        return None;
    }
    if *ty == Type::Float
        && let Some(Value::Int(integer)) = value.value()
    {
        return float(integer.to_string().parse().ok()?);
    }
    Some(value)
}

pub(super) fn initializer(
    world: &World,
    part: Part<'_>,
    facts: &mut Facts,
    expr: &ast::Expr,
    ty: &Type,
) -> Option<Constant> {
    let at = span(part.file, expr.range);
    let Some(value) = folded(world, &world.reed.scopes[part.scope], facts, expr) else {
        facts.error(
            at,
            "reed.constant-required",
            "expected a representable compile-time constant",
        );
        return None;
    };
    convert(world, value, ty, at, facts)
}

impl Program<'_> {
    /// Pending constants are revisited only while a declaration was resolved.
    /// Cycles and non-constant references therefore terminate without recursion.
    pub(super) fn constants(
        &self,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let mut pending = Vec::new();
        for &part in &self.parts {
            for member in &part.fragment.members {
                let ast::MemberKind::Binding(binding) = &member.kind else {
                    continue;
                };
                if binding.kind != ast::BindingKind::Const {
                    continue;
                }
                let at = part.at(&member.name);
                super::signatures::modifiers(
                    part,
                    &member.modifiers,
                    &["pub", "private"],
                    &[],
                    facts,
                );
                let Some(expr) = &binding.initializer else {
                    facts.error(
                        at,
                        "reed.constant-required",
                        "a constant requires an initializer",
                    );
                    continue;
                };
                let access = Access::explicit(&member.modifiers).unwrap_or(Access::Private);
                if access != Access::Private && binding.ty.is_none() {
                    facts.error(
                        at,
                        "reed.type-required",
                        "public constants need an explicit type",
                    );
                }
                let ty = binding.ty.as_ref().map(|node| {
                    check_type(
                        world,
                        &world.reed.scopes[part.scope],
                        part.file,
                        node,
                        facts,
                    )
                });
                pending.push((part, &member.name, expr, access, ty));
            }
        }
        while !pending.is_empty() {
            let before = pending.len();
            let mut unresolved = Vec::new();
            for (part, name, expr, access, declared) in pending {
                checkpoint(cancelled)?;
                let mut refs = Facts::default();
                let Some(value) = folded(world, &world.reed.scopes[part.scope], &mut refs, expr)
                else {
                    unresolved.push((part, name, expr, access, declared));
                    continue;
                };
                facts.merge(refs);
                let at = part.at(name);
                let ty = declared.unwrap_or_else(|| value.ty.clone());
                if ty == Type::None {
                    facts.error(
                        at,
                        "reed.type-required",
                        "give this none constant a nullable reference type",
                    );
                    continue;
                }
                let Some(value) = convert(world, value, &ty, span(part.file, expr.range), facts)
                else {
                    continue;
                };
                declare(world, part, name, access, ty, value, facts);
            }
            pending = unresolved;
            if before == pending.len() {
                break;
            }
        }
        for (part, name, ..) in pending {
            facts.error(part.at(name),"reed.constant-required","constant contains a cycle, an inaccessible name or an unsupported constant expression");
        }
        Ok(())
    }
}

fn declare(
    world: &mut World,
    part: Part<'_>,
    name: &ast::Name,
    access: Access,
    ty: Type,
    value: Constant,
    facts: &mut Facts,
) {
    let at = part.at(name);
    let symbol = Symbol::Member {
        namespace: MemberNamespace::Variable,
        script: part.name().into(),
        name: internal(part.name(), &name.text),
    };
    let entry = Entry {
        symbol: symbol.clone(),
        access,
        read: Some(access),
        write: None,
        inline: None,
        constant: Some(value),

        info: MemberInfo {
            name: name.text.clone(),
            ty: ty.clone(),
            kind: MemberKind::Variable,
            global: false,
            native: false,
            parameters: Vec::new(),
            property: PropertyForm::NotProperty,
            definition: Some(at),
        },
    };
    if super::signatures::insert(world, part, None, entry, facts) {
        facts.declare(at, symbol, ty);
    }
}
