//! Body checking uses exact lexical names. Its output contains only resolved
//! declarations, places, explicit conversions and evaluated expressions.
use folio_hir::{BinaryOperator as Op, Block, Place, ReceiverKind};

use super::{
    AnalysisCancelled, AnalysisView, Arc, BTreeMap, Binding, Body, BodyNodes, Constant,
    DeclarationFact, Entry, ExprId, ExpressionFact, ExpressionKind as E, Facts, FileId, HashSet,
    HirMemberKind, Implementation, Job, MemberFact, MemberKind, NameRef, ParameterDefault, Program,
    ReedOccurrence, Scope, SourceSpan, Statement, Symbol, TextRange, Type, WorkingAnalysis, World,
    assignable, ast, base, check_type, checkpoint, constants, display,
    incremental::{Checked, Reuse},
    nullable, reference, span, types,
};

mod calls;
mod control;
mod defer;
mod events;
mod expression;
mod inference;
mod library;
mod literals;
mod loops;
mod matching;
mod named;
mod patterns;
mod places;
mod statements;
mod states;

#[derive(Clone)]
struct Local {
    declaration: DeclarationFact,
    mutable: bool,
    constant: Option<Constant>,
}

#[derive(Clone, Default)]
struct Flow {
    present: HashSet<Symbol>,
    initialized: HashSet<Symbol>,
}

impl Flow {
    fn intersect(&mut self, other: &Self) {
        self.present.retain(|key| other.present.contains(key));
        self.initialized
            .retain(|key| other.initialized.contains(key));
    }
}

/// A body has one arena even when it has nested blocks. Lexical scopes have
/// separate end offsets so completion never leaks an inner local.
struct Binder<'a> {
    world: &'a World,
    scope: &'a Scope,
    member: &'a MemberFact,
    file: FileId,
    global: bool,
    block_end: usize,
    nodes: BodyNodes,
    facts: Facts,
    locals: BTreeMap<String, Local>,
    /// Immutable aliases retain their state source without changing the PEX String ABI.
    state_aliases: std::collections::HashMap<SourceSpan, ExprId>,
    scoped_locals: Vec<super::ScopedLocal>,
    declarations: Vec<DeclarationFact>,
    flow: Flow,
    /// Facts common to the condition's false edge and every break in this loop.
    loop_exit: Option<Flow>,
    /// Local writes delayed until exit, limited to the current loop body.
    pending: Vec<defer::Write>,
    /// Set while checking cleanup code, which cannot return from the caller.
    deferred_writes: Option<HashSet<Symbol>>,
    temporary: usize,
    cancelled: &'a dyn Fn() -> bool,
    interrupted: bool,
}

impl Program<'_> {
    pub(in super::super) fn bind(
        self,
        view: &AnalysisView,
        analysis: &mut WorkingAnalysis,
        world: &mut World,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let mut facts = std::mem::take(&mut world.reed.facts);
        let mut reuse = Reuse::new(view, analysis, world, cancelled)?;
        self.infer(view, analysis, world, &mut facts, &mut reuse, cancelled)?;
        for job in self.jobs {
            checkpoint(cancelled)?;
            let script = &mut analysis
                .units
                .get_mut(&job.part.owner)
                .expect("registered owner")
                .script;
            let member = &script.members[job.id.0];
            let source = view
                .shared_text(job.part.file)
                .expect("body has a source file");
            let checked = if let Some(prior) = reuse.lookup(world, job, member, &source) {
                prior
            } else {
                let checked = Arc::new(check_body(view, world, member, job, cancelled)?);
                reuse.retain(world, job, member, source, Arc::clone(&checked));
                checked
            };
            attach_body(job, script, world, &mut facts, &checked);
        }
        reuse.finish(world);
        library::bind_instances(
            &self.templates,
            view,
            analysis,
            world,
            &mut facts,
            cancelled,
        )?;
        for issue in facts.diagnostics.drain(..) {
            if let Some(at) = issue.primary {
                analysis.diagnostics.entry(at.file).or_default().push(issue);
            } else {
                analysis.project_diagnostics.push(issue);
            }
        }
        world.reed.facts = facts;
        Ok(())
    }
}

fn attach_body(
    job: Job<'_>,
    script: &mut super::Script,
    world: &mut World,
    facts: &mut Facts,
    checked: &Checked,
) {
    if !checked.locals.is_empty() {
        job.part
            .scope_mut(world)
            .locals
            .insert(job.syntax.range().start, Arc::clone(&checked.locals));
    }
    let mut body = checked.body.clone();
    body.member = job.id;
    script.bodies.push(body);
    script.declarations.extend_from_slice(&checked.declarations);
    facts.merge(checked.facts.clone());
}

fn check_body(
    view: &AnalysisView,
    world: &World,
    member: &MemberFact,
    job: Job<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Checked, AnalysisCancelled> {
    let mut binder = Binder::new(view, world, member, job, cancelled);
    let value = binder.implementation(job.syntax);
    if binder.interrupted {
        return Err(AnalysisCancelled);
    }
    let value_type = binder.ty(value);
    let at = binder.nodes[value].span;
    let statement = if matches!(value_type, Type::Never) {
        Statement::Expression(value)
    } else if member.ty == Type::Void {
        if !matches!(value_type, Type::Void | Type::Error) {
            binder.facts.error(at,"reed.return-type-required","declare a return type for a value-producing function or discard the value with a semicolon");
        }
        Statement::Expression(value)
    } else if value_type == Type::Void {
        binder.facts.error(
            at,
            "reed.missing-return",
            format!("this path does not return {}", display(&member.ty)),
        );
        Statement::Expression(value)
    } else {
        binder.coerce(value, &member.ty);
        Statement::Return {
            span: at,
            value: Some(value),
        }
    };
    let entry = vec![binder.nodes.push_stmt(statement)];

    Ok(Checked {
        body: Body {
            member: job.id,
            nodes: binder.nodes,
            entry,
        },
        declarations: binder.declarations,
        facts: binder.facts,
        locals: binder.scoped_locals.into(),
    })
}

impl<'a> Binder<'a> {
    fn new(
        view: &'a AnalysisView,
        world: &'a World,
        member: &'a MemberFact,
        job: Job<'_>,
        cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        let file = job.part.file;
        let text = view.text(file).expect("body source");
        let extent = job.syntax.range();
        let mut this = Self {
            world,
            scope: job.part.scope(world),
            member,
            file,
            global: matches!(member.kind, HirMemberKind::Function { global: true, .. }),
            block_end: extent.end,
            nodes: BodyNodes::default(),
            facts: Facts::default(),
            locals: BTreeMap::new(),
            state_aliases: std::collections::HashMap::new(),
            scoped_locals: Vec::new(),
            declarations: Vec::new(),
            flow: Flow::default(),
            loop_exit: None,
            pending: Vec::new(),
            deferred_writes: None,
            temporary: 0,
            cancelled,
            interrupted: false,
        };
        for parameter in &member.parameters {
            let at = parameter.span;
            let name = text
                .get(at.range.start..at.range.end)
                .unwrap_or(&parameter.name);
            if name == "_" && matches!(member.kind, HirMemberKind::Function { event: true, .. }) {
                // The VM still passes this slot under its contract name.
                continue;
            }
            let symbol = Symbol::Parameter {
                owner: Box::new(member.symbol.clone()),
                name: parameter.name.clone(),
            };
            let declaration = DeclarationFact {
                symbol,
                ty: parameter.ty.clone(),
                span: at,
            };
            this.define(
                name,
                Local {
                    declaration,
                    mutable: false,
                    constant: None,
                },
                extent.start,
                true,
            );
        }
        this
    }

    fn define(&mut self, name: &str, local: Local, start: usize, initialized: bool) {
        let d = &local.declaration;
        let item = ReedOccurrence {
            span: d.span,
            symbol: d.symbol.clone(),
            ty: d.ty.clone(),
            definition: Some(d.span),
            declaration: true,
        };
        self.scoped_locals.push(super::ScopedLocal {
            scope: TextRange {
                start,
                end: self.block_end,
            },
            declaration: item.clone(),
            mutable: local.mutable,
        });
        self.facts
            .occurrences
            .entry(self.file)
            .or_default()
            .push(item);
        if initialized {
            self.flow.initialized.insert(d.symbol.clone());
        }
        self.declarations.push(d.clone());
        self.locals.insert(name.into(), local);
    }

    fn implementation(&mut self, source: Implementation<'_>) -> ExprId {
        match source {
            Implementation::Expression(expr) => self.expr_expected(expr, Some(&self.member.ty)),
            Implementation::Block(block) => self.block_expected(block, Some(&self.member.ty)),
        }
    }

    fn stopped(&mut self) -> bool {
        self.interrupted |= (self.cancelled)();
        self.interrupted
    }

    fn at(&self, range: TextRange) -> SourceSpan { span(self.file, range) }

    fn ty(&self, id: ExprId) -> Type { self.nodes[id].result_type().clone() }

    fn exits(&self, value: ExprId) -> bool { self.nodes[value].ty == Type::Never }

    // Only operands that must run can eliminate the caller's continuation.
    // Keep the operation and its operands intact for source order and tooling.
    fn requires_exit(&self, kind: &E) -> bool {
        match kind {
            E::Binary {
                operator,
                left,
                right,
            } => {
                self.exits(*left)
                    || (!matches!(operator.kind, Op::And | Op::Or) && self.exits(*right))
            },
            E::Call { arguments, .. } => arguments.iter().any(|arg| self.exits(arg.value)),
            E::Place(Place::Element { index, .. }) => self.exits(*index),
            E::If { condition, .. } => self.exits(*condition),
            E::NewArray { length, .. } => self.exits(*length),
            E::Unary { operand, .. } => self.exits(*operand),
            _ => false,
        }
    }

    fn push(&mut self, span: SourceSpan, ty: Type, kind: E, binding: Option<Binding>) -> ExprId {
        let ty = if self.requires_exit(&kind) {
            Type::Never
        } else {
            ty
        };
        self.nodes.push_expr(ExpressionFact {
            span,
            ty,
            kind,
            binding,
            conversion: None,
        })
    }

    fn missing(&mut self, at: SourceSpan) -> ExprId { self.push(at, Type::Error, E::Missing, None) }

    fn error(&mut self, at: SourceSpan, code: &str, message: impl Into<String>) -> ExprId {
        self.facts.error(at, code, message);
        self.missing(at)
    }

    fn coerce(&mut self, id: ExprId, to: &Type) {
        let from = self.ty(id);
        if from == *to
            || matches!(from, Type::Error | Type::Never)
            || matches!(to, Type::Error | Type::Never)
        {
            return;
        }
        if !assignable(self.world, &from, to) {
            self.facts.error(
                self.nodes[id].span,
                "reed.type-mismatch",
                format!("expected {}, found {}", display(to), display(&from)),
            );
        } else if !matches!(to,Type::Nullable(inner) if from == Type::None || inner.same_type(&from))
        {
            self.nodes[id].conversion = Some(to.clone());
        }
    }

    fn literal(&mut self, at: SourceSpan, value: Constant) -> ExprId {
        if value.value().is_none() {
            return self.error(
                at,
                "reed.invalid-literal",
                "literal is malformed or out of range for Skyrim",
            );
        }
        self.push(at, Type::of_literal(&value), E::Literal(value), None)
    }
}
