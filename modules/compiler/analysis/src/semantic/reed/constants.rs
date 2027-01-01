//! Constant evaluation is intentionally separate from runtime body execution.
//! It produces a checked target literal, never a new source expression.
use std::collections::{HashMap, VecDeque};

use super::{
    super::{AnalysisCancelled, cancellation::checkpoint},
    Access, Constant, ConstantValue as Value, Entry, Facts, MemberInfo, MemberKind,
    MemberNamespace, OwnerId, Part, Program, PropertyForm, Scope, SourceSpan, Symbol, Type, World,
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
            // Discover all forward references in one pass. A pending left
            // operand must not hide dependencies in the right operand.
            let left = evaluate(left, resolve);
            if matches!(op.as_str(), "in" | "!in")
                && let E::Range {
                    start,
                    end,
                    inclusive,
                } = &right.kind
            {
                let start = evaluate(start, resolve);
                let end = evaluate(end, resolve);
                let (item, start, end) = (left?, start?, end?);
                let (Value::Int(x), Value::Int(lo), Value::Int(hi)) = (
                    item.value.value()?,
                    start.value.value()?,
                    end.value.value()?,
                ) else {
                    return None;
                };
                let found = lo <= x && if *inclusive { x <= hi } else { x < hi };
                return Folded::literal(Constant::from((found == (op == "in")).to_string()));
            }
            let right = evaluate(right, resolve);
            let (left, right) = (left?, right?);
            if matches!(left.ty, Type::Enum { .. }) || matches!(right.ty, Type::Enum { .. }) {
                if left.ty != right.ty {
                    return None;
                }
                if matches!(left.ty, Type::Enum { flags: true, .. })
                    && matches!(op.as_str(), "|" | "&" | "in" | "!in")
                {
                    return Some(Folded {
                        value: combine_flags(&left.value, op, &right.value)?,
                        ty: if matches!(op.as_str(), "in" | "!in") {
                            Type::Bool
                        } else {
                            left.ty
                        },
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
        "in" => return Some(Constant::from(((a & b) == *a).to_string())),
        "!in" => return Some(Constant::from(((a & b) != *a).to_string())),
        _ => return None,
    };
    Some(Constant::from(result.to_string()))
}

/// Locals shadow the first name in both Owner.Constant and Owner.Type.Variant.
pub(super) fn qualifier_root(receiver: &ast::Expr) -> Option<&ast::Name> {
    let root = match &receiver.kind {
        ast::ExprKind::Member { receiver, .. } => receiver.as_ref(),
        _ => receiver,
    };
    let ast::ExprKind::Name(name) = &root.kind else {
        return None;
    };
    Some(name)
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
    let qualifier = match owner {
        Some(q) => Some(world.qualifier(scope, &q.text)?),
        None => None,
    };
    let entry = world.value(scope, qualifier, &name.text)?;
    if !matches!(entry.symbol, Symbol::Enum { .. }) {
        return None;
    }
    if let (Some(q), Some(owner)) = (owner, qualifier) {
        let binding = world.owner(owner)?;
        facts.record(
            span(scope.file, q.range),
            binding.symbol,
            Type::Script(owner.to_owned()),
            binding.definition,
            false,
        );
    }
    facts.reference(span(scope.file, name.range), &entry);
    Some(entry)
}

pub(super) fn resolve(
    world: &World,
    scope: &Scope,
    facts: &mut Facts,
    qualifier: Option<&ast::Expr>,
    name: &ast::Name,
) -> Option<Folded> {
    resolve_waiting(world, scope, facts, qualifier, name, &mut |_, _| {})
}

fn resolve_waiting(
    world: &World,
    scope: &Scope,
    facts: &mut Facts,
    qualifier: Option<&ast::Expr>,
    name: &ast::Name,
    pending: &mut dyn FnMut(OwnerId, &str),
) -> Option<Folded> {
    let file = scope.file;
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
        let owner = world.qualifier(scope, &qualifier.text)?;
        let Some(binding) = world.owner(owner) else {
            if let Some(message) = world.disabled_module(owner) {
                facts.error(span(file, qualifier.range), "reed.skse-disabled", message);
            }
            return None;
        };
        facts.record(
            span(file, qualifier.range),
            binding.symbol,
            Type::Script(owner.to_owned()),
            binding.definition,
            false,
        );
        Some(owner)
    } else {
        None
    };
    let entry = world.lookup_value(scope, owner_name, &name.text, pending)?;
    if !entry.visible(&scope.owner) || matches!(entry.symbol, Symbol::ModEvent { .. }) {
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
    let before = facts.diagnostics.len();
    let Some(value) = folded(world, part.scope(world), facts, expr) else {
        if facts.diagnostics.len() != before {
            return None;
        }
        facts.error(
            at,
            "reed.constant-required",
            "expected a representable compile-time constant",
        );
        return None;
    };
    convert(world, value, ty, at, facts)
}

struct Pending<'a> {
    part: Part<'a>,
    name: &'a ast::Name,
    expr: &'a ast::Expr,
    access: Access,
    declared: Option<Type>,
    remaining: usize,
}

impl Program<'_> {
    fn pending_constants(
        &self,
        world: &World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Option<Pending<'_>>>, AnalysisCancelled> {
        let mut pending = Vec::new();
        for &part in &self.parts {
            for member in &part.fragment.members {
                let ast::MemberKind::Binding(binding) = &member.kind else {
                    continue;
                };
                if binding.kind != ast::BindingKind::Const {
                    continue;
                }
                checkpoint(cancelled)?;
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
                let ty = binding
                    .ty
                    .as_ref()
                    .map(|node| check_type(world, part.scope(world), part.file, node, facts));
                pending.push(Some(Pending {
                    part,
                    name: &member.name,
                    expr,
                    access,
                    declared: ty,
                    remaining: 0,
                }));
            }
        }
        Ok(pending)
    }

    /// Evaluate each expression once, then at most once more when all its
    /// forward references are available. Cycles stay pending without recursion.
    pub(super) fn constants(
        &self,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let mut pending = self.pending_constants(world, facts, cancelled)?;
        let mut waiting = HashMap::<OwnerId, HashMap<String, Vec<usize>>>::new();
        let mut ready = (0..pending.len()).collect::<VecDeque<_>>();
        while let Some(index) = ready.pop_front() {
            checkpoint(cancelled)?;
            let mut job = pending[index].take().expect("queued constant");
            let Pending {
                part, name, expr, ..
            } = job;
            let scope = part.scope(world);
            let mut refs = Facts::default();
            let mut wait_for = |owner, member: &str| {
                waiting
                    .entry(owner)
                    .or_default()
                    .entry(member.into())
                    .or_default()
                    .push(index);
                job.remaining += 1;
            };
            let value = evaluate(expr, &mut |qualifier, reference| {
                resolve_waiting(world, scope, &mut refs, qualifier, reference, &mut wait_for)
            });
            let Some(value) = value else {
                if job.remaining == 0 && !refs.diagnostics.is_empty() {
                    facts.merge(refs);
                    continue;
                }
                pending[index] = Some(job);
                continue;
            };
            facts.merge(refs);
            let at = part.at(name);
            let ty = job.declared.unwrap_or_else(|| value.ty.clone());
            if ty == Type::None {
                facts.error(
                    at,
                    "reed.type-required",
                    "give this none constant a nullable reference type",
                );
                continue;
            }
            let Some(value) = convert(world, value, &ty, span(part.file, expr.range), facts) else {
                continue;
            };
            if declare(world, part, name, job.access, ty, value, facts)
                && let Some(users) = waiting
                    .get_mut(&part.owner)
                    .and_then(|owner| owner.remove(&name.text))
            {
                for user in users {
                    let dependent = pending[user].as_mut().expect("waiting constant");
                    dependent.remaining -= 1;
                    if dependent.remaining == 0 {
                        ready.push_back(user);
                    }
                }
            }
        }
        for Pending { part, name, .. } in pending.into_iter().flatten() {
            checkpoint(cancelled)?;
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
) -> bool {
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
    if !super::signatures::insert(world, part, None, entry, facts) {
        return false;
    }
    facts.declare(at, symbol, ty);
    true
}
