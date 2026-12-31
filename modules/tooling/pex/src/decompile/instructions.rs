//! Lift individual instructions. No output is published for a member if
//! one operation cannot be expressed in the Skyrim source dialect.
use folio_format_pex::{PexInstruction, PexOpcode as Op, PexValue as Value};
use folio_profiles::TargetProfile;

use super::{
    expr::{Action, Expr},
    symbols::{Frame, identifier, is_void, literal, source_type},
};

impl Frame<'_> {
    fn name(&self, value: Value) -> Result<&str, String> {
        if let Value::Identifier(id) = value {
            self.context.text(id)
        } else {
            Err(format!("expected identifier, found {value:?}"))
        }
    }

    fn value(&self, value: Value) -> Result<Expr, String> {
        let Value::Identifier(id) = value else {
            return Ok(Expr::Literal(literal(self.context.file, value)?));
        };
        let raw = self.context.text(id)?;
        if let Some(slot) = self.slot(raw) {
            if is_void(&self.slots[slot].ty) {
                return Ok(Expr::Literal("None".into()));
            }
            return Ok(Expr::Slot(slot));
        }
        if raw.eq_ignore_ascii_case("self") {
            if self.function.is_global {
                return Err("Self is unavailable in a global function".into());
            }
            return Ok(Expr::Literal("Self".into()));
        }
        if let Some(field) = self.context.field(raw)? {
            if field.auto {
                self.context.resolve_self_property(field.name)?;
            }
            return Ok(Expr::Field(self.field_name(identifier(field.name)?)));
        }
        if let Some(property) = self.inherited.get(&raw.to_ascii_lowercase()) {
            return Ok(Expr::Field(property.name.clone()));
        }
        // References to inherited storage are not present in the local field table.
        if self.context.parent.is_empty() || self.function.is_global {
            return Err(format!("unknown storage slot {raw:?}"));
        }
        // A decoded parameter or renamed local may have the same source name.
        self.context.inherited_field(raw)?;
        Ok(Expr::Field(format!("Self.{}", identifier(raw)?)))
    }

    fn property(&self, receiver: Value, name: Value) -> Result<Expr, String> {
        let name = identifier(self.name(name)?)?;
        let receiver = self.value(receiver)?;
        if matches!(&receiver, Expr::Literal(value) if value == "Self") {
            self.context.resolve_self_property(name)?;
        }
        Ok(Expr::Property(Box::new(receiver), name.to_owned()))
    }

    fn ty(&self, value: Value) -> Option<&str> {
        Some(match value {
            Value::Identifier(id) => {
                let name = self.context.file.resolve_string(id)?;
                if name.eq_ignore_ascii_case("self") {
                    self.context.name
                } else if let Some(slot) = self.slot(name) {
                    &self.slots[slot].ty
                } else if let Some(property) = self.inherited.get(&name.to_ascii_lowercase()) {
                    property.ty?
                } else if let Some(field) = self.context.field(name).ok()? {
                    field.ty
                } else {
                    self.context.inherited_field(name).ok()??.ty()?
                }
            },
            Value::Float(_) => "Float",
            Value::Integer(_) => "Int",
            Value::Bool(_) => "Bool",
            Value::String(_) => "String",
            Value::None => "None",
        })
    }

    fn destination_type(&self, dest: Value) -> Result<String, String> {
        source_type(
            self.ty(dest)
                .ok_or_else(|| format!("cannot establish the type of destination {dest:?}"))?,
        )
    }

    fn assign(&self, dest: Value, expression: Expr) -> Result<Action, String> {
        if matches!(expression, Expr::Call(..))
            && (matches!(dest, Value::None)
                || self.ty(dest).is_some_and(is_void)
                || self.name(dest)?.eq_ignore_ascii_case("::NoneVar"))
        {
            return Ok(Action::Evaluate(expression));
        }
        let lhs = self.value(dest)?;
        if !matches!(lhs, Expr::Field(_) | Expr::Slot(_)) {
            return Err(format!("invalid destination {dest:?}"));
        }
        Ok(Action::Assign(lhs, expression))
    }

    fn call(
        &self,
        instruction: &PexInstruction,
        receiver: Expr,
        method: Value,
        dest: Value,
    ) -> Result<Action, String> {
        let name = identifier(self.name(method)?)?.to_owned();
        let arguments = instruction
            .variadic_arguments
            .iter()
            .map(|value| self.value(*value))
            .collect::<Result<Vec<_>, _>>()?;
        self.assign(dest, Expr::Call(Box::new(receiver), name, arguments))
    }

    pub(super) fn lift(&self, instruction: &PexInstruction) -> Result<Action, String> {
        let args = &instruction.arguments;
        if !instruction.variadic_arguments.is_empty()
            && !matches!(
                instruction.opcode,
                Op::CallMethod | Op::CallParent | Op::CallStatic
            )
        {
            return Err("unexpected variable arguments".into());
        }
        match (instruction.opcode, args.as_slice()) {
            (opcode, &[dest, left, right]) if binary(opcode).is_some() => {
                let op = binary(opcode).expect("binary operator already matched");
                self.assign(
                    dest,
                    Expr::binary(op, self.value(left)?, self.value(right)?),
                )
            },
            (opcode @ (Op::Not | Op::INeg | Op::FNeg), &[dest, operand]) => {
                let op = if opcode == Op::Not { "!" } else { "-" };
                self.assign(dest, Expr::Unary(op, Box::new(self.value(operand)?)))
            },
            (Op::Assign, &[dest, value]) => self.assign(dest, self.value(value)?),
            (Op::Cast, &[dest, input]) => {
                let ty = self.destination_type(dest)?;
                let value = self.value(input)?;
                // CK inserts CAST None for contextual conversions to a
                // reference or array. It rejects that cast in explicit PSC.
                if self.ty(input).is_some_and(|source| {
                    source.eq_ignore_ascii_case(&ty)
                        || is_void(source) && !super::SKYRIM.is_primitive(&ty)
                }) {
                    self.assign(dest, value)
                } else {
                    self.assign(dest, Expr::Cast(Box::new(value), ty))
                }
            },
            (Op::JmpT | Op::JmpF, &[value, _]) => Ok(Action::Test(self.value(value)?)),
            (Op::CallMethod, &[method, receiver, dest]) => {
                self.call(instruction, self.value(receiver)?, method, dest)
            },
            (Op::CallParent, &[method, dest]) => {
                self.call(instruction, Expr::Literal("Parent".into()), method, dest)
            },
            (Op::CallStatic, &[script, method, dest]) => {
                let receiver = Expr::Literal(identifier(self.name(script)?)?.to_owned());
                self.call(instruction, receiver, method, dest)
            },
            (Op::Return, &[value]) => {
                if is_void(self.context.text(self.function.return_type_name)?) {
                    if !matches!(value, Value::None) && !self.ty(value).is_some_and(is_void) {
                        return Err("a void callable returns a value".into());
                    }
                    Ok(Action::Return(None))
                } else {
                    Ok(Action::Return(Some(self.value(value)?)))
                }
            },
            (Op::PropGet, &[name, receiver, dest]) => {
                self.assign(dest, self.property(receiver, name)?)
            },
            (Op::PropSet, &[name, receiver, value]) => Ok(Action::Assign(
                self.property(receiver, name)?,
                self.value(value)?,
            )),
            _ => self.array(instruction),
        }
    }

    fn array(&self, instruction: &PexInstruction) -> Result<Action, String> {
        match (instruction.opcode, instruction.arguments.as_slice()) {
            (Op::ArrayCreate, &[dest, Value::Integer(size)]) => {
                if size < 1 || size.unsigned_abs() > TargetProfile::skyrim_se().max_array_length {
                    return Err(format!("unsupported array length {size}"));
                }
                let ty = self.destination_type(dest)?;
                let Some(element) = ty.strip_suffix("[]") else {
                    return Err(format!(
                        "array creation requires an array destination, found {ty}"
                    ));
                };
                self.assign(dest, Expr::NewArray(element.to_owned(), size))
            },
            (Op::ArrayLength, &[dest, array]) => self.assign(
                dest,
                Expr::Property(Box::new(self.value(array)?), "Length".into()),
            ),
            (Op::ArrayGetElement, &[dest, array, index]) => self.assign(
                dest,
                Expr::Index(Box::new(self.value(array)?), Box::new(self.value(index)?)),
            ),
            (Op::ArraySetElement, &[array, index, value]) => {
                let item = Expr::Index(Box::new(self.value(array)?), Box::new(self.value(index)?));
                Ok(Action::Assign(item, self.value(value)?))
            },
            (
                opcode @ (Op::ArrayFindElement | Op::ArrayRFindElement),
                &[array, dest, value, start],
            ) => {
                let method = if opcode == Op::ArrayFindElement {
                    "Find"
                } else {
                    "RFind"
                };
                self.assign(
                    dest,
                    Expr::Call(
                        Box::new(self.value(array)?),
                        method.into(),
                        vec![self.value(value)?, self.value(start)?],
                    ),
                )
            },
            _ => Err(format!(
                "invalid operands for {}",
                instruction.opcode.name()
            )),
        }
    }
}

fn binary(op: Op) -> Option<&'static str> {
    Some(match op {
        Op::IAdd | Op::FAdd | Op::StrCat => "+",
        Op::ISub | Op::FSub => "-",
        Op::IMul | Op::FMul => "*",
        Op::IDiv | Op::FDiv => "/",
        Op::IMod => "%",
        Op::CmpEq => "==",
        Op::CmpLt => "<",
        Op::CmpLte => "<=",
        Op::CmpGt => ">",
        Op::CmpGte => ">=",
        _ => return None,
    })
}
