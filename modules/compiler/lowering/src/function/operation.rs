//! Select Skyrim operations for ordered MIR computations. Receivers, source
//! argument order, implicit conversions and control flow are already bound.
use folio_hir::{BinaryOperator, Type, UnaryOperator};
use folio_mir::{Dispatch, Op as Operation, Operand, Place, Rewrite, Rvalue};
use folio_profiles::Feature;
use folio_skyrim_ir::{Op, SlotId, UnaryOp, Value};
use folio_source::SourceSpan;

use super::{FunctionLowerer, constant, target_type};

impl FunctionLowerer<'_> {
    pub(super) fn operation(&mut self, op: &Operation, at: SourceSpan) -> Option<()> {
        let op = match op {
            Operation::Declare(id) => {
                self.local(*id)?;
                return Some(());
            },
            Operation::Rewrite(kind) => {
                return self.select(
                    match kind {
                        Rewrite::ShortCircuit => Feature::ShortCircuitBoolean,
                        Rewrite::UnaryPlus => Feature::UnaryPlus,
                    },
                    at,
                );
            },
            Operation::Store { place, value } => {
                let value = self.value(value, at)?;
                match place {
                    Place::Storage(storage) => Op::Assign(self.slot(storage, at)?, value),
                    Place::Property { name, receiver } => Op::PropertySet {
                        name: name.clone(),
                        receiver: self.value(receiver, at)?,
                        value,
                    },
                    Place::Element { array, index } => Op::ArraySet {
                        array: self.value(array, at)?,
                        index: self.value(index, at)?,
                        value,
                    },
                }
            },
            Operation::Compute { dest, value } => {
                let ty = &self.body.locals[dest.0].ty;
                let dest = self.local(*dest)?;
                self.compute(dest, ty, value, at)?
            },
        };
        self.emit(op, at);
        Some(())
    }

    fn compute(&mut self, dest: SlotId, ty: &Type, value: &Rvalue, at: SourceSpan) -> Option<Op> {
        Some(match value {
            Rvalue::Load(place) => match place {
                Place::Property { name, receiver } => Op::PropertyGet {
                    name: name.clone(),
                    receiver: self.value(receiver, at)?,
                    dest,
                },
                Place::Element { array, index } => Op::ArrayGet {
                    array: self.value(array, at)?,
                    index: self.value(index, at)?,
                    dest,
                },
                Place::Storage(storage) => Op::Assign(dest, Value::Slot(self.slot(storage, at)?)),
            },
            Rvalue::Cast { value, implicit } => {
                if *implicit {
                    self.select(Feature::ImplicitConversion, at)?;
                }
                Op::Cast(dest, self.value(value, at)?)
            },
            Rvalue::Unary { operator, operand } => self.unary(dest, ty, *operator, operand, at)?,
            Rvalue::Binary {
                operator,
                operand_type,
                left,
                right,
                compound,
            } => {
                let code = if *compound {
                    "target.compound-operator"
                } else {
                    "target.binary-operator"
                };
                let op = self.binary(*operator, operand_type, code)?;
                if *compound {
                    self.select(Feature::CompoundAssignment, operator.span)?;
                }
                let left = self.value(left, at)?;
                let right = self.value(right, at)?;
                if operator.kind == BinaryOperator::NotEqual {
                    let equal = self.temp(&Type::Bool, at)?;
                    self.emit(
                        Op::Binary {
                            operator: op,
                            dest: equal,
                            left,
                            right,
                        },
                        at,
                    );
                    Op::Unary {
                        operator: UnaryOp::Not,
                        dest,
                        value: Value::Slot(equal),
                    }
                } else {
                    Op::Binary {
                        operator: op,
                        dest,
                        left,
                        right,
                    }
                }
            },
            Rvalue::NewArray {
                element,
                length,
                literal,
                length_span,
            } => self.new_array(dest, element, length, *literal, *length_span, at)?,
            Rvalue::ArrayLength(array) => {
                self.select(Feature::ArrayLength, at)?;
                Op::ArrayLength {
                    dest,
                    array: self.value(array, at)?,
                }
            },
            Rvalue::Call {
                name,
                dispatch,
                arguments,
            } => self.call(name, dispatch, dest, arguments, at)?,
        })
    }

    fn unary(
        &mut self,
        dest: SlotId,
        ty: &Type,
        operator: UnaryOperator,
        operand: &Operand,
        at: SourceSpan,
    ) -> Option<Op> {
        let operator = match (operator, ty) {
            (UnaryOperator::Negative, Type::Int) => UnaryOp::NegInt,
            (UnaryOperator::Negative, Type::Float) => UnaryOp::NegFloat,
            (UnaryOperator::Not, Type::Bool) => UnaryOp::Not,
            _ => {
                self.issue(
                    "target.unary-operator",
                    format!("unsupported unary operator {operator:?}"),
                    at,
                );
                return None;
            },
        };
        Some(Op::Unary {
            operator,
            dest,
            value: self.value(operand, at)?,
        })
    }

    fn new_array(
        &mut self,
        dest: SlotId,
        element: &Type,
        length: &Operand,
        literal: bool,
        length_span: SourceSpan,
        at: SourceSpan,
    ) -> Option<Op> {
        if target_type(element).is_none() {
            self.issue(
                "target.array-element",
                "array element type cannot be represented",
                at,
            );
            return None;
        }
        let size = match length {
            Operand::Constant { literal: value, .. } if literal => constant(value, &Type::Int),
            _ => None,
        };
        let Some(Value::Int(size)) = size else {
            self.issue(
                "target.array-size",
                "Skyrim array length must be an integer literal",
                length_span,
            );
            return None;
        };
        let limit = self.target.max_array_length;
        if !u32::try_from(size).is_ok_and(|size| (1..=limit).contains(&size)) {
            self.issue(
                "target.array-size",
                format!("Skyrim array length must be between 1 and {limit}"),
                length_span,
            );
            return None;
        }
        self.select(Feature::ArrayCreation, at)?;
        Some(Op::ArrayCreate {
            dest,
            length: Value::Int(size),
        })
    }

    fn call(
        &mut self,
        name: &str,
        dispatch: &Dispatch,
        dest: SlotId,
        arguments: &[Operand],
        at: SourceSpan,
    ) -> Option<Op> {
        let name = name.to_owned();
        let args = arguments
            .iter()
            .map(|arg| self.value(arg, at))
            .collect::<Option<Vec<_>>>()?;
        Some(match dispatch {
            Dispatch::Global { script } => Op::CallStatic {
                script: script.clone(),
                name,
                dest,
                args,
            },
            Dispatch::Parent => {
                self.select(Feature::ParentDispatch, at)?;
                Op::CallParent { name, dest, args }
            },
            Dispatch::Method { receiver } => Op::CallMethod {
                name,
                receiver: self.value(receiver, at)?,
                dest,
                args,
            },
            Dispatch::ArrayFind { array, reverse } => {
                self.select(Feature::ArraySearch, at)?;
                let Ok([value, start]) = <[Value; 2]>::try_from(args) else {
                    self.issue(
                        "lowering.array-call",
                        "array search requires a value and a start index",
                        at,
                    );
                    return None;
                };
                Op::ArrayFind {
                    reverse: *reverse,
                    dest,
                    array: self.value(array, at)?,
                    value,
                    start,
                }
            },
        })
    }
}
