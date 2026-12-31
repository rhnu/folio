//! Construct symbolic control flow before target storage and opcode selection.
use std::collections::HashMap;

use folio_diagnostics::Diagnostic;
use folio_hir::{ExprId, MemberFact, Symbol, Type};
use folio_source::SourceSpan;

use crate::{
    BlockId, Body, Error, Local, LocalId, Op, Operand, Place, Rvalue, Storage, Terminator, issue,
};

mod call;
mod expression;
mod flow;
mod statement;

use flow::Flow;

pub(super) fn lower(
    member: &MemberFact,
    body: &folio_hir::Body,
    strict: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Body, Error> {
    let mut builder = Builder {
        member,
        body,
        cancelled,
        strict,
        slots: HashMap::new(),
        effects: vec![None; body.nodes.expressions().len()],
        locals: Vec::new(),
        flow: Flow::default(),
        loop_targets: None,
        deferred: Vec::new(),
        cleanup_bindings: None,
        interrupted: false,
        errors: Vec::new(),
    };
    for (index, parameter) in member.parameters.iter().enumerate() {
        builder.slots.insert(
            Symbol::Parameter {
                owner: Box::new(member.symbol.clone()),
                name: parameter.name.clone(),
            },
            Storage::Parameter(index),
        );
    }
    builder.begin();
    builder.scope(&body.entry, None);
    if builder.interrupted || cancelled() {
        return Err(Error::Cancelled);
    }
    if builder.flow.is_open() && builder.errors.is_empty() {
        if member.ty == Type::Void {
            builder
                .flow
                .terminate(Terminator::Return(Operand::Unit), member.span);
        } else {
            builder.issue(
                "target.missing-return",
                "non-void function may complete without a return value",
                member.span,
            );
        }
    }
    if !builder.errors.is_empty() {
        return Err(Error::Rejected(builder.errors));
    }
    let blocks = builder.flow.finish().ok_or_else(|| {
        Error::Rejected(vec![issue(
            "lowering.open-block",
            "unresolved control-flow edge",
            member.span,
        )])
    })?;
    Ok(Body {
        locals: builder.locals,
        blocks,
        expansions: Vec::new(),
    })
}

struct LoopTargets {
    header: BlockId,
    end: BlockId,
    cleanup_depth: usize,
}

struct Builder<'a> {
    member: &'a MemberFact,
    body: &'a folio_hir::Body,
    strict: bool,
    cancelled: &'a dyn Fn() -> bool,
    slots: HashMap<Symbol, Storage>,
    /// Static effects are shared by every visit to the same HIR expression.
    effects: Vec<Option<Effect>>,
    locals: Vec<Local>,
    flow: Flow,
    loop_targets: Option<LoopTargets>,
    /// Lexically active cleanups along the path currently being lowered.
    deferred: Vec<ExprId>,
    /// Bindings introduced by the current copy of a cleanup, excluding temporaries.
    cleanup_bindings: Option<Vec<&'a Symbol>>,
    interrupted: bool,
    errors: Vec<Diagnostic>,
}

impl Builder<'_> {
    fn begin(&mut self) {
        let block = self.flow.reserve();
        self.flow.enter(block);
    }

    fn stop(&mut self) -> bool {
        self.interrupted |= (self.cancelled)();
        self.interrupted
    }

    fn issue(&mut self, code: &str, message: impl Into<String>, span: SourceSpan) {
        self.errors.push(issue(code, message, span));
    }

    fn local(&mut self, local: Local) -> LocalId {
        let id = LocalId(self.locals.len());
        self.locals.push(local);
        id
    }

    fn temp(&mut self, ty: &Type, span: SourceSpan) -> LocalId {
        self.local(Local {
            name: None,
            ty: ty.clone(),
            span,
            needs_default: false,
        })
    }

    fn compute(&mut self, ty: &Type, value: Rvalue, span: SourceSpan) -> Operand {
        let dest = self.temp(ty, span);
        self.flow.emit(Op::Compute { dest, value }, span);
        Operand::Storage(Storage::Local(dest))
    }

    fn assign(&mut self, slot: LocalId, value: Operand, span: SourceSpan) {
        self.flow.emit(
            Op::Store {
                place: Place::Storage(Storage::Local(slot)),
                value,
            },
            span,
        );
    }

    /// Calls can change fields by re-entering the instance. A later block
    /// expression can additionally reassign a frame variable in this body.
    fn capture(&mut self, value: Operand, ty: &Type, span: SourceSpan, effect: Effect) -> Operand {
        let capture = match &value {
            Operand::Storage(Storage::Field(_)) => effect >= Effect::Call,
            Operand::Storage(Storage::Parameter(_)) => effect == Effect::Write,
            Operand::Storage(Storage::Local(id)) => {
                effect == Effect::Write && self.locals[id.0].name.is_some()
            },
            _ => false,
        };
        if !capture {
            return value;
        }
        let dest = self.temp(ty, span);
        self.assign(dest, value, span);
        Operand::Storage(Storage::Local(dest))
    }

    fn operand(&mut self, id: ExprId, effect: Effect) -> Option<Operand> {
        let value = self.expr(id)?;
        let expr = &self.body[id];
        Some(self.capture(value, expr.result_type(), expr.span, effect))
    }

    /// No nullable value may lose its presence requirement at a use site.
    /// `AssumeSome` is the only proof-producing operation in typed expressions.
    fn check_presence(&mut self, source: &Type, target: &Type, at: SourceSpan) {
        if self.strict
            && matches!(source, Type::None | Type::Nullable(_))
            && matches!(target, Type::Script(_) | Type::Array(_))
        {
            self.issue(
                "lowering.nullable-value",
                "a non-null reference requires a presence proof",
                at,
            );
        }
    }

    fn check_receiver(&mut self, id: ExprId) {
        let receiver = &self.body[id];
        if self.strict && matches!(receiver.result_type(), Type::Nullable(_) | Type::None) {
            self.issue(
                "lowering.nullable-receiver",
                "receiver requires a presence proof",
                receiver.span,
            );
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Effect {
    Pure,
    Call,
    Write,
}
