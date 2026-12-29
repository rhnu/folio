//! Bind lexical declarations, assignments and exits without encoding flow
//! in the spelling or order of generated Papyrus instructions.
use super::{
    Binder, Block, DeclarationFact, E, ExprId, Local, Place, Statement, Symbol, Type, ast,
    check_type, constants, control::safe_operation, display, expression, places::Access,
};

impl Binder<'_> {
    pub(super) fn block(&mut self, block: &ast::Block) -> ExprId {
        let outer = self.locals.clone();
        let end = std::mem::replace(&mut self.block_end, block.range.end);
        let mut statements = Block::new();
        let mut exits = false;
        for stmt in &block.statements {
            if self.stopped() {
                break;
            }
            let transfer = self.statement(stmt, &mut statements);
            exits |= transfer;
        }
        let tail = block.tail.as_ref().map(|expr| self.expr(expr));
        let ty = if exits {
            Type::Never
        } else {
            tail.map_or(Type::Void, |value| self.ty(value))
        };
        self.block_end = end;
        self.locals = outer;
        self.push(
            self.at(block.range),
            ty,
            E::Block { statements, tail },
            None,
        )
    }

    fn statement(&mut self, stmt: &ast::Stmt, statements: &mut Block) -> bool {
        let at = self.at(stmt.range);
        let mut exits = false;
        let value = match &stmt.kind {
            ast::StmtKind::Expr(expr) => {
                let value = if let Some(operation) = safe_operation(expr) {
                    self.safe(operation, None, self.at(expr.range), true)
                } else {
                    self.expr(expr)
                };
                exits = self.ty(value) == Type::Never;
                Statement::Expression(value)
            },
            ast::StmtKind::Return(expr) => {
                let value = expr.as_ref().map(|e| self.expr(e));
                match (&self.member.ty, value) {
                    (Type::Void, Some(_)) => self.facts.error(
                        at,
                        "folio.return-type-required",
                        "a return value needs an explicit return type",
                    ),
                    (Type::Void | Type::Error, None) => {},
                    (expected, Some(id)) => self.coerce(id, expected),
                    (expected, None) => self.facts.error(
                        at,
                        "folio.missing-return",
                        format!("expected a return value of type {}", display(expected)),
                    ),
                }
                exits = true;
                Statement::Return { span: at, value }
            },
            ast::StmtKind::Local {
                name,
                binding,
                otherwise,
            } => {
                return self.local_statement(stmt, name, binding, otherwise.as_ref(), statements);
            },
            ast::StmtKind::Assign { target, op, value } => self.assignment(stmt, target, op, value),
            ast::StmtKind::While { condition, body } => {
                // A second trip through a loop may see a different mutable value.
                // Stable declarations remain narrowed across the back edge.
                for local in self.locals.values().filter(|l| l.mutable) {
                    self.flow.present.remove(&local.declaration.symbol);
                }
                let test = self.expr(condition);
                self.coerce(test, &Type::Bool);
                let before = self.flow.clone();
                self.refine(condition, true);
                let inner = self.block(body);
                let body = vec![self.nodes.push_stmt(Statement::Expression(inner))];
                self.flow = before;
                self.refine(condition, false);
                Statement::While {
                    span: at,
                    condition: test,
                    body,
                }
            },
        };
        statements.push(self.nodes.push_stmt(value));
        exits
    }

    fn local_statement(
        &mut self,
        stmt: &ast::Stmt,
        name: &ast::Name,
        binding: &ast::Binding,
        otherwise: Option<&ast::Block>,
        statements: &mut Block,
    ) -> bool {
        let at = self.at(name.range);
        let declared = binding
            .ty
            .as_ref()
            .map(|t| check_type(self.world, self.scope, self.file, t, &mut self.facts));
        let is_const = binding.kind == ast::BindingKind::Const;
        let mutable = binding.kind == ast::BindingKind::Var;
        let mut constant = None;
        let mut value = None;
        let mut inferred = None;
        if let Some(expr) = &binding.initializer {
            if is_const {
                constant = constants::evaluate(expr, &mut |qualifier, name| {
                    if qualifier.is_none()
                        && let Some(local) = self.locals.get(&name.text)
                    {
                        let d = &local.declaration;
                        self.facts.record(
                            self.at(name.range),
                            d.symbol.clone(),
                            d.ty.clone(),
                            Some(d.span),
                            false,
                        );
                        return local.constant.clone();
                    }
                    constants::resolve(self.world, self.scope, &mut self.facts, qualifier, name)
                });
                if let Some(literal) = &constant {
                    inferred = Some(Type::of_literal(literal));
                } else {
                    self.facts.error(
                        at,
                        "folio.constant-required",
                        "expected a compile-time constant",
                    );
                }
            } else {
                let initial = self.expr(expr);
                let id = if let Some(block) = otherwise {
                    self.unwrap_or_exit(initial, block)
                } else {
                    initial
                };
                inferred = Some(self.ty(id));
                value = Some(id);
            }
        } else if !mutable || otherwise.is_some() {
            self.facts.error(
                at,
                "folio.initializer-required",
                "this declaration requires an initializer",
            );
        }
        let ty = match declared.or(inferred) {
            None | Some(Type::None | Type::Void | Type::Never) => {
                self.facts.error(at,"folio.type-required","the initializer does not identify a value type. Add a type annotation or a value");
                Type::Error
            },
            Some(ty) => ty,
        };
        if let Some(id) = value {
            self.coerce(id, &ty);
        }
        if let Some(literal) = constant.take() {
            constant = constants::convert(self.world, literal, &ty, at, &mut self.facts);
        }
        let symbol = Symbol::Local {
            owner: Box::new(self.member.symbol.clone()),
            name: name.text.clone(),
            identity: name.range.start,
        };
        let declaration = DeclarationFact {
            symbol,
            ty,
            span: at,
        };
        let local = Local {
            declaration: declaration.clone(),
            mutable,
            constant,
        };
        self.define(
            &name.text,
            local,
            stmt.range.end,
            value.is_some() || is_const,
        );
        if !is_const {
            statements.push(
                self.nodes
                    .push_stmt(Statement::Variable { declaration, value }),
            );
        }
        value.is_some_and(|id| self.ty(id) == Type::Never)
    }

    fn assignment(
        &mut self,
        stmt: &ast::Stmt,
        target: &ast::Expr,
        op: &str,
        expr: &ast::Expr,
    ) -> Statement {
        let compound = if op == "=" {
            None
        } else {
            let symbol = op.strip_suffix('=').unwrap_or(op);
            expression::binary_operator(symbol).map(|op_kind| {
                op_kind.at(self.operator_span(target.range.end, expr.range.start, op))
            })
        };
        let place = self.place(
            target,
            if compound.is_some() {
                Access::Update
            } else {
                Access::Write
            },
        );
        let ty = self.ty(place);
        let value = self.expr(expr);
        self.coerce(value, &ty);
        if let Some(operator) = compound
            && !expression::arithmetic(operator.kind, &ty)
            && ty != Type::Error
        {
            self.facts.error(
                operator.span,
                "folio.invalid-compound",
                format!("operator {op} is not available on {}", display(&ty)),
            );
        }
        if let E::Place(Place::Frame) = self.nodes[place].kind
            && let Some(binding) = &self.nodes[place].binding
        {
            self.flow.initialized.insert(binding.symbol.clone());
            self.flow.present.remove(&binding.symbol);
        }
        Statement::Assignment {
            span: self.at(stmt.range),
            target: place,
            value,
            compound,
        }
    }
}
