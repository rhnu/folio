//! Shared function lowering state, lifecycle, and Skyrim IR allocation.
use folio_hir::{BinaryOperator, BinaryOperatorToken, MemberNamespace};
use folio_mir::{Body, LocalId, Operand, Storage};
use folio_skyrim_ir::{BasicBlock, BlockId, FunctionOrigin, Instruction, Terminator};

use super::{
    BTreeSet, BinaryOp, Decision, Diagnostic, Feature, FlagScope, Function, HashMap, Local,
    LoweringError, MemberFact, MemberKind, MirType, Op, SlotId, SourceSpan, Symbol, TargetProfile,
    Type, UserFlag, Value, constant, flag_bits, member_name, reject, target_type,
};
mod operation;

/// Select the physical slots once in script scope. Owner identity remains intact
/// even when a child and two ancestors declare equally named private fields.
pub(super) struct Layout<'a> {
    fields: BTreeSet<String>,
    storage: HashMap<Symbol, SlotId>,
    constants: HashMap<&'a Symbol, &'a MemberFact>,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> Layout<'a> {
    /// Existing Auto storage can have a compiler-specific physical name.
    pub(super) fn bind_existing_auto(&mut self, script: &str, name: &str, field: usize) {
        self.storage.insert(
            Symbol::Member {
                script: script.to_owned(),
                name: name.to_owned(),
                namespace: MemberNamespace::Property,
            },
            SlotId::Inherited(field),
        );
    }

    pub(super) fn new(
        source: &'a folio_hir::Script,
        script: &folio_skyrim_ir::Script,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        let mut fields = BTreeSet::new();
        let mut storage = HashMap::new();
        for (index, field) in script.variables.iter().enumerate() {
            fields.insert(field.name.to_ascii_lowercase());
            storage.insert(
                Symbol::Member {
                    script: script.name.clone(),
                    name: field.name.clone(),
                    namespace: MemberNamespace::Variable,
                },
                SlotId::Field(index),
            );
        }
        for (index, field) in script.external_slots.iter().enumerate() {
            fields.insert(field.name.to_ascii_lowercase());
            storage.insert(
                Symbol::Member {
                    script: field.owner.clone(),
                    name: field.name.clone(),
                    namespace: MemberNamespace::Variable,
                },
                SlotId::Inherited(index),
            );
        }
        for property in &script.properties {
            if let Some(slot) = property.auto_var {
                storage.insert(
                    Symbol::Member {
                        script: script.name.clone(),
                        name: property.name.clone(),
                        namespace: MemberNamespace::Property,
                    },
                    slot,
                );
            }
        }
        let constants = source
            .members
            .iter()
            .filter(|member| {
                matches!(
                    member.kind,
                    MemberKind::Property {
                        auto: true,
                        read_only: true
                    }
                )
            })
            .map(|member| (&member.symbol, member))
            .collect();
        Self {
            fields,
            storage,
            constants,
            cancelled,
        }
    }
}

/// Owns one function's Skyrim IR, diagnostics, and allocation counters across lowering phases.
pub(super) struct FunctionLowerer<'a> {
    layout: &'a Layout<'a>,
    member: &'a MemberFact,
    body: &'a Body,
    target: TargetProfile,
    function: Function,
    slots: Vec<Option<SlotId>>,
    void_result: Option<SlotId>,
    shadowing_parameters: HashMap<String, usize>,
    used_names: BTreeSet<String>,
    instructions: Vec<Instruction>,
    errors: Vec<Diagnostic>,
    decisions: Vec<Decision>,
    user_flags: &'a [UserFlag],
}

impl<'a> FunctionLowerer<'a> {
    pub(super) fn new(
        layout: &'a Layout<'a>,
        member: &'a MemberFact,
        body: &'a Body,
        target: TargetProfile,
        user_flags: &'a [UserFlag],
    ) -> Result<Self, Diagnostic> {
        let (event, global, native) = match &member.kind {
            MemberKind::Function {
                event,
                global,
                native,
            } => (*event, *global, *native),
            _ => {
                return Err(reject(
                    "lowering.missing-member",
                    "expected a callable signature",
                    member.span,
                ));
            },
        };
        let name = member_name(&member.symbol)
            .ok_or_else(|| {
                reject(
                    "lowering.missing-member",
                    "invalid callable identity",
                    member.span,
                )
            })?
            .to_owned();
        let state = match &member.symbol {
            Symbol::StateMember { state, .. } => state.clone(),
            _ => String::new(),
        };
        let mut function = Function {
            name,
            state,
            return_type: required_type(&member.ty, member.span)?,
            parameters: Vec::new(),
            locals: Vec::new(),
            blocks: Vec::new(),
            origin: FunctionOrigin::Source,
            flags: 0,
            is_global: global,
            is_native: native,
            is_event: event,
            source: member.span,
        };

        // The VM reserves its built-in slots in every frame. An ordinary
        // field can conflict only when this body actually accesses it.
        let mut shadowing_parameters = HashMap::new();
        let mut used_names = BTreeSet::new();
        for (index, parameter) in member.parameters.iter().enumerate() {
            let name = if folio_skyrim_ir::is_reserved_slot_name(&parameter.name) {
                format!("::folio_arg{index}")
            } else {
                parameter.name.clone()
            };
            let key = name.to_ascii_lowercase();
            if !global && !native && layout.fields.contains(&key) {
                shadowing_parameters.insert(key.clone(), index);
            }
            used_names.insert(key);
            function.parameters.push(Local {
                name,
                ty: required_type(&parameter.ty, parameter.span)?,
            });
        }
        Ok(Self {
            layout,
            member,
            body,
            target,
            function,
            slots: vec![None; body.locals.len()],
            void_result: None,
            shadowing_parameters,
            used_names,
            instructions: Vec::new(),
            errors: Vec::new(),
            decisions: Vec::new(),
            user_flags,
        })
    }

    fn issue(&mut self, code: &str, message: impl Into<String>, span: SourceSpan) {
        self.errors.push(reject(code, message, span));
    }

    fn select(&mut self, feature: Feature, span: SourceSpan) -> Option<()> {
        let decision = super::select(self.target.abi, feature, span)
            .map_err(|issue| self.errors.push(issue))
            .ok()?;
        self.decisions.push(decision);
        Some(())
    }

    fn binary(&mut self, operator: BinaryOperatorToken, ty: &Type, code: &str) -> Option<BinaryOp> {
        if operator.kind == BinaryOperator::Remainder {
            match ty {
                Type::Int => self.select(Feature::IntegerRemainder, operator.span)?,
                Type::Float => self.select(Feature::FloatRemainder, operator.span)?,
                _ => {},
            }
        }
        binary_op(operator.kind, ty).or_else(|| {
            self.issue(
                code,
                format!("unsupported {:?} operator for {ty:?}", operator.kind),
                operator.span,
            );
            None
        })
    }

    fn emit(&mut self, op: Op, source: SourceSpan) {
        self.instructions.push(Instruction { op, source });
    }

    fn temp(&mut self, ty: &Type, span: SourceSpan) -> Option<SlotId> {
        let ty = required_type(ty, span)
            .map_err(|error| self.errors.push(error))
            .ok()?;
        let index = self.function.locals.len();
        // The source grammar reserves the :: prefix for compiler storage.
        self.function.locals.push(Local {
            name: format!("::folio_temp{index}"),
            ty,
        });
        Some(SlotId::Local(index))
    }

    pub(super) fn lower(&mut self) -> Result<(), LoweringError> {
        self.function.flags = flag_bits(
            &self.member.flags,
            self.user_flags,
            FlagScope::Function,
            self.member.span,
            &mut self.errors,
        );
        if self.function.is_native {
            return Ok(());
        }
        let live = self.body.reachable();
        let mut indices = Vec::with_capacity(live.len());
        let mut count = 0;
        for &used in &live {
            indices.push(BlockId(count));
            count += usize::from(used);
        }
        for (index, block) in self.body.blocks.iter().enumerate() {
            if !live[index] {
                continue;
            }
            self.instructions(block)?;
            if let Some(terminator) = self.terminator(block, &indices) {
                self.function.blocks.push(BasicBlock {
                    instructions: std::mem::take(&mut self.instructions),
                    terminator,
                    source: block.source,
                });
            }
        }

        // Check discarded source against the same target rules without
        // publishing unreachable operations, frame slots or feature uses.
        if count != live.len() {
            let locals = self.function.locals.len();
            let decisions = self.decisions.len();
            self.shadowing_parameters.clear();
            for (index, block) in self.body.blocks.iter().enumerate() {
                if live[index] {
                    continue;
                }
                self.instructions(block)?;
                if !matches!(block.terminator, folio_mir::Terminator::Unreachable) {
                    self.terminator(block, &indices);
                }
                self.instructions.clear();
            }
            self.function.locals.truncate(locals);
            self.decisions.truncate(decisions);
        }
        Ok(())
    }

    fn instructions(&mut self, block: &folio_mir::BasicBlock) -> Result<(), LoweringError> {
        if (self.layout.cancelled)() {
            return Err(LoweringError::Cancelled);
        }
        for instruction in &block.instructions {
            if (self.layout.cancelled)() {
                return Err(LoweringError::Cancelled);
            }
            let before = self.errors.len();
            if self
                .operation(&instruction.op, instruction.source)
                .is_none()
                && self.errors.len() == before
            {
                self.issue(
                    "lowering.invalid-place",
                    "unable to bind symbolic storage to the target",
                    instruction.source,
                );
            }
        }
        Ok(())
    }

    fn terminator(
        &mut self,
        block: &folio_mir::BasicBlock,
        indices: &[BlockId],
    ) -> Option<Terminator> {
        use folio_mir::Terminator as End;
        Some(match &block.terminator {
            End::Goto(id) => Terminator::Goto(indices[id.0]),
            End::Return(value) => Terminator::Return(self.value(value, block.source)?),
            End::Branch {
                condition,
                when_true,
                when_false,
            } => Terminator::Branch {
                condition: self.value(condition, block.source)?,
                when_true: indices[when_true.0],
                when_false: indices[when_false.0],
            },
            End::Unreachable => {
                self.issue(
                    "lowering.open-block",
                    "unreachable terminator in live code",
                    block.source,
                );
                return None;
            },
        })
    }

    pub(super) fn finish(self) -> (Option<Function>, Vec<Diagnostic>, Vec<Decision>) {
        let function = self.errors.is_empty().then_some(self.function);
        (function, self.errors, self.decisions)
    }

    fn local(&mut self, id: LocalId) -> Option<SlotId> {
        if let Some(slot) = self.slots[id.0] {
            return Some(slot);
        }
        let local = &self.body.locals[id.0];
        let slot = if let Some(name) = &local.name {
            let index = self.function.locals.len();
            let key = name.to_ascii_lowercase();
            let name = if folio_skyrim_ir::is_reserved_slot_name(name)
                || self.layout.fields.contains(&key)
                || !self.used_names.insert(key)
            {
                format!("::folio_local{index}")
            } else {
                name.clone()
            };
            self.function.locals.push(Local {
                name,
                ty: required_type(&local.ty, local.span)
                    .map_err(|e| self.errors.push(e))
                    .ok()?,
            });
            SlotId::Local(index)
        } else if local.ty == Type::Void {
            // A void call must have a destination, but Skyrim IR forbids
            // reading it. The same slot can receive every such result.
            if let Some(slot) = self.void_result {
                slot
            } else {
                let slot = self.temp(&local.ty, local.span)?;
                self.void_result = Some(slot);
                slot
            }
        } else {
            self.temp(&local.ty, local.span)?
        };
        self.slots[id.0] = Some(slot);
        Some(slot)
    }

    fn slot(&mut self, storage: &Storage, at: SourceSpan) -> Option<SlotId> {
        match storage {
            Storage::Parameter(index) => Some(SlotId::Parameter(*index)),
            Storage::Local(id) => self.local(*id),
            Storage::Field(symbol) => {
                let Some(slot) = self.layout.storage.get(symbol.as_ref()).copied() else {
                    self.issue(
                        "lowering.invalid-place",
                        "missing field or automatic property storage",
                        at,
                    );
                    return None;
                };
                // PEX puts parameters and fields in one namespace. Rename a
                // shadowing parameter only if this function uses the field.
                if let Symbol::Member {
                    name,
                    namespace: MemberNamespace::Variable,
                    ..
                } = symbol.as_ref()
                    && let Some(index) =
                        self.shadowing_parameters.remove(&name.to_ascii_lowercase())
                {
                    let parameter = &mut self.function.parameters[index];
                    parameter.name = self.target.abi.shadowing_parameter(index, &parameter.name);
                }
                Some(slot)
            },
        }
    }

    fn value(&mut self, operand: &Operand, at: SourceSpan) -> Option<Value> {
        match operand {
            Operand::Unit | Operand::None => Some(Value::None),
            Operand::SelfRef => Some(Value::Slot(SlotId::SelfRef)),
            Operand::Storage(storage) => self.slot(storage, at).map(Value::Slot),
            Operand::SignedInt(value) => Some(Value::Int(*value)),
            Operand::Default(ty) => Some(super::default_value(ty)),
            Operand::Constant { literal, ty } => constant(literal, ty).or_else(|| {
                self.issue(
                    "target.invalid-literal",
                    "literal cannot be represented by target",
                    at,
                );
                None
            }),
            Operand::ReadOnly(symbol) => {
                let Some(member) = self.layout.constants.get(symbol.as_ref()) else {
                    self.issue("lowering.invalid-place", "missing read-only property", at);
                    return None;
                };
                let Some(value) = member
                    .initial_literal
                    .as_ref()
                    .and_then(|c| constant(c, &member.ty))
                else {
                    self.issue(
                        "target.property-initializer",
                        "missing read-only property constant",
                        at,
                    );
                    return None;
                };
                // None has no receiver type. Retain the declaration's object
                // or array type through a typed temporary for target validation.
                if value == Value::None
                    && matches!(
                        member.ty,
                        Type::Array(_) | Type::Script(_) | Type::Nullable(_)
                    )
                {
                    let dest = self.temp(&member.ty, at)?;
                    self.emit(Op::Assign(dest, Value::None), at);
                    Some(Value::Slot(dest))
                } else {
                    Some(value)
                }
            },
        }
    }
}

fn required_type(ty: &Type, span: SourceSpan) -> Result<MirType, Diagnostic> {
    target_type(ty).ok_or_else(|| {
        reject(
            "target.invalid-type",
            "unrepresentable type in function",
            span,
        )
    })
}

fn binary_op(operator: BinaryOperator, ty: &Type) -> Option<BinaryOp> {
    use BinaryOperator::{
        Add, Divide, Equal, Greater, GreaterEqual, Less, LessEqual, Multiply, NotEqual, Remainder,
        Subtract,
    };
    Some(match (operator, ty) {
        (Add, Type::String) => BinaryOp::AddString,
        (Add, Type::Float) => BinaryOp::AddFloat,
        (Add, Type::Int) => BinaryOp::AddInt,
        (Subtract, Type::Float) => BinaryOp::SubFloat,
        (Subtract, Type::Int) => BinaryOp::SubInt,
        (Multiply, Type::Float) => BinaryOp::MulFloat,
        (Multiply, Type::Int) => BinaryOp::MulInt,
        (Divide, Type::Float) => BinaryOp::DivFloat,
        (Divide, Type::Int) => BinaryOp::DivInt,
        (Remainder, Type::Int) => BinaryOp::ModInt,
        (Equal | NotEqual, _) => BinaryOp::Eq,
        (Less, _) => BinaryOp::Lt,
        (LessEqual, _) => BinaryOp::Lte,
        (Greater, _) => BinaryOp::Gt,
        (GreaterEqual, _) => BinaryOp::Gte,
        _ => return None,
    })
}
