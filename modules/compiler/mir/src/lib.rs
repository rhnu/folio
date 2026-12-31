//! Source-language control flow. All expressions become ordered operations on
//! symbolic storage. No VM slot names, opcodes or target limits occur here.
use std::collections::BTreeMap;

use folio_diagnostics::{Diagnostic, Severity};
use folio_hir::{
    BinaryOperatorToken, Constant, MemberId, MemberKind, Script, Symbol, Type, UnaryOperator,
};
use folio_source::SourceSpan;

mod build;
mod expand;

/// A function body is keyed by its definition, not by a file or a spelling.
/// Native declarations have no graph. Removed helpers have no residual calls.
#[derive(Debug)]
pub struct Program {
    pub bodies: BTreeMap<MemberId, Body>,
    /// Decisions for this consumer. A module may expand in one script and be
    /// shared in another, even when both calls refer to the same declaration.
    pub inlining: BTreeMap<MemberId, InlineDecision>,
}

/// The reason recorded by the expander, before unused helpers are removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineDecision {
    Required,
    Automatic,
    AboveThreshold { cost: usize, limit: usize },
    GrowthLimit,
    RecursiveDependency,
}

#[derive(Debug)]
pub enum Error {
    Cancelled,
    Rejected(Vec<Diagnostic>),
}

fn issue(code: &str, message: impl Into<String>, at: SourceSpan) -> Diagnostic {
    Diagnostic::new(code, Severity::Error, message).at(at)
}

/// Construct the complete set of executable bodies before deciding which calls
/// can be expanded. A cancelled or invalid graph is never returned.
///
/// # Errors
/// Returns cancellation or diagnostics for invalid bindings and control flow.
pub fn build(source: &Script, cancelled: &dyn Fn() -> bool) -> Result<Program, Error> {
    let mut bodies = BTreeMap::new();
    let mut errors = Vec::new();
    for body in &source.bodies {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let Some(member) = source.members.get(body.member.0) else {
            errors.push(Diagnostic::new(
                "lowering.missing-member",
                Severity::Error,
                "body requires a callable declaration",
            ));
            continue;
        };
        if !matches!(member.kind, MemberKind::Function { .. }) || bodies.contains_key(&body.member)
        {
            errors.push(issue(
                "lowering.missing-member",
                "body requires a unique callable declaration",
                member.span,
            ));
            continue;
        }
        if matches!(member.kind, MemberKind::Function { native: true, .. }) {
            if !body.entry.is_empty() {
                errors.push(issue(
                    "target.native-body",
                    "native function cannot contain a body",
                    member.span,
                ));
            }
            continue;
        }
        match build_body(source, body, cancelled) {
            Ok(graph) => {
                bodies.insert(body.member, graph);
            },
            Err(Error::Rejected(issues)) => errors.extend(issues),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
        }
    }
    if !errors.is_empty() {
        return Err(Error::Rejected(errors));
    }
    for (index, member) in source.members.iter().enumerate() {
        if matches!(member.kind, MemberKind::Function { native: false, .. })
            && !bodies.contains_key(&MemberId(index))
        {
            errors.push(issue(
                "lowering.missing-body",
                "non-native callable requires an analyzed body",
                member.span,
            ));
        }
    }
    if !errors.is_empty() {
        return Err(Error::Rejected(errors));
    }
    let inlining = expand::inline(source, &mut bodies, cancelled)?;
    Ok(Program { bodies, inlining })
}

/// Compile one isolated body with the same expression and statement rules used
/// by a whole script. The surrounding declarations need not supply bodies.
///
/// # Errors
/// Returns cancellation or diagnostics for an invalid callable or body.
pub fn build_body(
    source: &Script,
    body: &folio_hir::Body,
    cancelled: &dyn Fn() -> bool,
) -> Result<Body, Error> {
    let member = source
        .members
        .get(body.member.0)
        .filter(|member| matches!(member.kind, MemberKind::Function { native: false, .. }))
        .ok_or_else(|| {
            Error::Rejected(vec![Diagnostic::new(
                "lowering.missing-member",
                Severity::Error,
                "expected a non-native callable",
            )])
        })?;
    build::lower(
        member,
        body,
        source.language == folio_hir::SourceLanguage::Reed,
        cancelled,
    )
}

/// A graph starts at block zero. Disconnected blocks retain unreachable source
/// for diagnostics. They do not occupy storage or emit code in the target.
#[derive(Clone, Debug, Default)]
pub struct Body {
    pub blocks: Vec<BasicBlock>,
    pub locals: Vec<Local>,
    pub expansions: Vec<Expansion>,
}

impl Body {
    pub fn reachable(&self) -> Vec<bool> {
        let mut reachable = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return reachable;
        }
        let mut pending = vec![BlockId(0)];
        while let Some(block) = pending.pop() {
            if std::mem::replace(&mut reachable[block.0], true) {
                continue;
            }
            match self.blocks[block.0].terminator {
                Terminator::Goto(next) => pending.push(next),
                Terminator::Branch {
                    when_true,
                    when_false,
                    ..
                } => pending.extend([when_true, when_false]),
                Terminator::Return(_) | Terminator::Unreachable => {},
            }
        }
        reachable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockId(pub usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalId(pub usize);

/// Nested inline calls retain both the source of an operation and the path of
/// call sites through which it entered the current body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpansionId(pub usize);

#[derive(Clone, Debug)]
pub struct Expansion {
    pub member: MemberId,
    pub call_site: SourceSpan,
    pub parent: Option<ExpansionId>,
}

#[derive(Clone, Debug)]
pub struct Local {
    pub name: Option<String>,
    pub ty: Type,
    pub span: SourceSpan,
    /// A declaration without an initializer relies on a fresh invocation's
    /// default value. Inlining inside a loop must restore it once per call.
    pub needs_default: bool,
}

#[derive(Clone, Debug)]
pub struct BasicBlock {
    pub instructions: Vec<Instruction>,
    pub terminator: Terminator,
    pub source: SourceSpan,
    pub expansion: Option<ExpansionId>,
}

#[derive(Clone, Debug)]
pub enum Terminator {
    Return(Operand),
    Goto(BlockId),
    Branch {
        condition: Operand,
        when_true: BlockId,
        when_false: BlockId,
    },
    Unreachable,
}

#[derive(Clone, Debug)]
pub struct Instruction {
    pub op: Op,
    pub source: SourceSpan,
    pub expansion: Option<ExpansionId>,
}

/// Field and Auto storage stay symbolic until a concrete object layout is known.
#[derive(Clone, Debug)]
pub enum Storage {
    Local(LocalId),
    Parameter(usize),
    Field(Box<Symbol>),
}

#[derive(Clone, Debug)]
pub enum Operand {
    Unit,
    /// The only value of the untyped null literal. It needs no storage at a join.
    None,
    SelfRef,
    Storage(Storage),
    Constant {
        literal: Constant,
        ty: Type,
    },
    /// A leading sign can make a magnitude representable only as a pair.
    SignedInt(i32),
    ReadOnly(Box<Symbol>),
    Default(Type),
}

#[derive(Clone, Debug)]
pub enum Place {
    Storage(Storage),
    Property { name: String, receiver: Operand },
    Element { array: Operand, index: Operand },
}

/// Control-flow rewrites with no remaining operation still participate in
/// target support checks, including when they occurred in unreachable source.
#[derive(Clone, Copy, Debug)]
pub enum Rewrite {
    UnaryPlus,
    ShortCircuit,
}

#[derive(Clone, Debug)]
pub enum Op {
    Declare(LocalId),
    Store { place: Place, value: Operand },
    Compute { dest: LocalId, value: Rvalue },
    Rewrite(Rewrite),
}

#[derive(Clone, Debug)]
pub enum Rvalue {
    Load(Place),
    Unary {
        operator: UnaryOperator,
        operand: Operand,
    },
    Binary {
        operator: BinaryOperatorToken,
        operand_type: Type,
        left: Operand,
        right: Operand,
        compound: bool,
    },
    Cast {
        value: Operand,
        implicit: bool,
    },
    ArrayLength(Operand),
    NewArray {
        element: Type,
        length: Operand,
        /// Keep the source form even when a computation forwards a constant.
        literal: bool,
        length_span: SourceSpan,
    },
    Call {
        name: String,
        dispatch: Dispatch,
        arguments: Vec<Operand>,
    },
}

#[derive(Clone, Debug)]
pub enum Dispatch {
    Global { script: String },
    Method { receiver: Operand },
    Parent,
    ArrayFind { array: Operand, reverse: bool },
}

#[cfg(test)]
mod tests;
