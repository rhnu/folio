//! Body checking uses exact lexical names. Its output contains only resolved
//! declarations, places, explicit conversions and evaluated expressions.
use folio_hir::{BinaryOperator as Op, Block, Place, ReceiverKind};

use super::{
    AnalysisCancelled, AnalysisView, Arc, BTreeMap, Binding, Body, BodyNodes, Constant,
    DeclarationFact, Entry, ExprId, ExpressionFact, ExpressionKind as E, Facts, FileId,
    FolioOccurrence, HashSet, HirMemberKind, Implementation, Job, MemberFact, MemberKind, NameRef,
    ParameterDefault, Program, Scope, SourceSpan, Statement, Symbol, TextRange, Type,
    WorkingAnalysis, World, assignable, ast, base, check_type, checkpoint, constants, display,
    incremental::{Checked, Reuse},
    nullable, reference, span, types,
};

mod calls;
mod control;
mod expression;
mod places;
mod statements;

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
    text: &'a str,
    global: bool,
    block_end: usize,
    nodes: BodyNodes,
    facts: Facts,
    locals: BTreeMap<String, Local>,
    declarations: Vec<DeclarationFact>,
    flow: Flow,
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
        let mut facts = std::mem::take(&mut world.folio.facts);
        self.infer(view, analysis, world, &mut facts, cancelled)?;
        let mut reuse = Reuse::new(view, analysis, world, cancelled)?;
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
                Arc::new(check_body(view, world, member, job, cancelled)?)
            };
            let mut body = checked.body.clone();
            body.member = job.id;
            script.bodies.push(body);
            script.declarations.extend_from_slice(&checked.declarations);
            facts.merge(checked.facts.clone());
            reuse.retain(world, job, member, source, checked);
        }
        reuse.finish(world);
        for issue in facts.diagnostics.drain(..) {
            if let Some(at) = issue.primary {
                analysis.diagnostics.entry(at.file).or_default().push(issue);
            } else {
                analysis.project_diagnostics.push(issue);
            }
        }
        world.folio.facts = facts;
        Ok(())
    }

    /// Only private expression bodies can omit a value type. They cannot
    /// affect the Papyrus or inter-script signature tables. Recheck the
    /// resulting bodies after inference to validate every argument and exit.
    fn infer(
        &self,
        view: &AnalysisView,
        analysis: &mut WorkingAnalysis,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let mut pending: Vec<_> = self.jobs.iter().copied().filter(|job| job.infer).collect();
        while !pending.is_empty() {
            let count = pending.len();
            let mut retry = Vec::new();
            for job in pending {
                checkpoint(cancelled)?;
                let script = &mut analysis
                    .units
                    .get_mut(&job.part.owner)
                    .expect("registered owner")
                    .script;
                let member = &script.members[job.id.0];
                let mut binder = Binder::new(view, world, member, job, cancelled);
                let value = binder.implementation(job.syntax);
                if binder.interrupted {
                    return Err(AnalysisCancelled);
                }
                let ty = binder.ty(value);
                if matches!(ty, Type::Error | Type::None | Type::Never) {
                    retry.push(job);
                    continue;
                }
                let at = member.span;
                let unit = world
                    .folio
                    .units
                    .get_mut(job.part.name())
                    .expect("registered unit");
                if let Some(entry) = unit
                    .names
                    .members
                    .values_mut()
                    .find(|e| e.info.definition == Some(at))
                {
                    entry.info.ty.clone_from(&ty);
                }
                for item in facts
                    .occurrences
                    .entry(at.file)
                    .or_default()
                    .iter_mut()
                    .filter(|i| i.span == at)
                {
                    item.ty.clone_from(&ty);
                }
                if let Some(declaration) = script.declarations.iter_mut().find(|d| d.span == at) {
                    declaration.ty.clone_from(&ty);
                }
                script.members_mut()[job.id.0].ty = ty;
            }
            pending = retry;
            if count == pending.len() {
                break;
            }
        }
        for job in pending {
            let at = analysis.units[&job.part.owner].script.members[job.id.0].span;
            facts.error(at,"folio.cannot-infer","cannot infer the return type. Add an explicit type to break a cycle or resolve an untyped result");
        }
        Ok(())
    }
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
            binder.facts.error(at,"folio.return-type-required","declare a return type for a value-producing function or discard the value with a semicolon");
        }
        Statement::Expression(value)
    } else if value_type == Type::Void {
        binder.facts.error(
            at,
            "folio.missing-return",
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
            scope: &world.folio.scopes[job.part.scope],
            member,
            file,
            text,
            global: matches!(member.kind, HirMemberKind::Function { global: true, .. }),
            block_end: extent.end,
            nodes: BodyNodes::default(),
            facts: Facts::default(),
            locals: BTreeMap::new(),
            declarations: Vec::new(),
            flow: Flow::default(),
            temporary: 0,
            cancelled,
            interrupted: false,
        };
        for parameter in &member.parameters {
            let at = parameter.span;
            let name = text
                .get(at.range.start..at.range.end)
                .unwrap_or(&parameter.name);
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
        let item = FolioOccurrence {
            span: d.span,
            symbol: d.symbol.clone(),
            ty: d.ty.clone(),
            definition: Some(d.span),
            declaration: true,
        };
        self.facts.locals.push((
            span(
                self.file,
                TextRange {
                    start,
                    end: self.block_end,
                },
            ),
            item.clone(),
        ));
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
            Implementation::Expression(expr) => self.expr(expr),
            Implementation::Block(block) => self.block(block),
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
                "folio.type-mismatch",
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
                "folio.invalid-literal",
                "literal is malformed or out of range for Skyrim",
            );
        }
        self.push(at, Type::of_literal(&value), E::Literal(value), None)
    }

    fn operator_span(&self, left: usize, right: usize, op: &str) -> SourceSpan {
        let start = self
            .text
            .get(left..right)
            .and_then(|s| s.find(op))
            .map_or(left, |i| left + i);
        self.at(TextRange {
            start,
            end: (start + op.len()).min(right).max(start),
        })
    }
}
