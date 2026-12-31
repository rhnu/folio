//! Bind lexical declarations, assignments and exits without encoding flow
//! in the spelling or order of generated Papyrus instructions.
use super::{
    Binder, Block, DeclarationFact, E, ExprId, Local, Place, Statement, Symbol, Type, ast,
    check_type, constants, control::safe_operation, display, expression, places::Access,
};

impl Binder<'_> {
    pub(super) fn block(&mut self, block: &ast::Block) -> ExprId {
        self.block_expected(block, None)
    }

    pub(super) fn block_expected(&mut self, block: &ast::Block, expected: Option<&Type>) -> ExprId {
        self.block_with_bindings(block, expected, &[])
    }

    pub(super) fn block_with_bindings(
        &mut self,
        block: &ast::Block,
        expected: Option<&Type>,
        bindings: &[(&ast::Name, ExprId)],
    ) -> ExprId {
        let outer = self.locals.clone();
        let pending = self.pending.len();
        let end = std::mem::replace(&mut self.block_end, block.range.end);
        let mut statements = Block::new();
        for &(name, value) in bindings {
            self.bind_value(name, value, block.range.start, &mut statements);
        }
        let mut exits = false;
        for stmt in &block.statements {
            if self.stopped() {
                break;
            }
            let transfer = self.statement(stmt, &mut statements);
            exits |= transfer;
        }
        let tail = block
            .tail
            .as_ref()
            .map(|expr| self.expr_expected(expr, expected));
        let ty = if exits {
            Type::Never
        } else {
            tail.map_or(Type::Void, |value| self.ty(value))
        };
        self.finish_scope(pending);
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
        let value = match &stmt.kind {
            ast::StmtKind::Expr(expr) => {
                let value = if let Some(operation) = safe_operation(expr) {
                    self.safe(operation, None, self.at(expr.range), true)
                } else {
                    self.expr(expr)
                };
                Statement::Expression(value)
            },
            ast::StmtKind::Defer(block) => self.defer(block),
            ast::StmtKind::Return(expr) => {
                if self.deferred_writes.is_some() {
                    self.facts.error(
                        at,
                        "reed.defer-return",
                        "return cannot leave a deferred block",
                    );
                }
                let value = expr
                    .as_ref()
                    .map(|e| self.expr_expected(e, Some(&self.member.ty)));
                match (&self.member.ty, value) {
                    (Type::Void, Some(_)) => self.facts.error(
                        at,
                        "reed.return-type-required",
                        "a return value needs an explicit return type",
                    ),
                    (Type::Void | Type::Error, None) => {},
                    (expected, Some(id)) => self.coerce(id, expected),
                    (expected, None) => self.facts.error(
                        at,
                        "reed.missing-return",
                        format!("expected a return value of type {}", display(expected)),
                    ),
                }
                Statement::Return { span: at, value }
            },
            ast::StmtKind::Local {
                name,
                binding,
                otherwise,
            } => {
                return self.local_statement(stmt, name, binding, otherwise.as_ref(), statements);
            },
            ast::StmtKind::Destructure {
                pattern,
                value,
                otherwise,
            } => {
                return self.destructure(at, pattern, value, otherwise, statements);
            },
            ast::StmtKind::Assign {
                target,
                op,
                op_range,
                value,
            } => self.assignment(stmt, target, op, self.at(*op_range), value),
            ast::StmtKind::While { condition, body } => self.while_loop(at, condition, body),
            ast::StmtKind::For {
                index,
                item,
                iterable,
                body,
            } => {
                return self.for_loop(at, index.as_ref(), item, iterable, body, statements);
            },
            ast::StmtKind::Break | ast::StmtKind::Continue => {
                self.loop_transfer(at, matches!(stmt.kind, ast::StmtKind::Break))
            },
        };
        let exits = match &value {
            Statement::Return { .. } | Statement::Break(_) | Statement::Continue(_) => true,
            Statement::Assignment { target, value, .. } => {
                self.exits(*target) || self.exits(*value)
            },
            Statement::Expression(id) | Statement::While { condition: id, .. } => self.exits(*id),
            _ => false,
        };
        statements.push(self.nodes.push_stmt(value));
        exits
    }

    fn local_constant(&mut self, expr: &ast::Expr) -> Option<constants::Folded> {
        constants::evaluate(expr, &mut |qualifier, name| {
            let root = match qualifier {
                Some(receiver) => constants::qualifier_root(receiver)?,
                None => name,
            };
            if let Some(local) = self.locals.get(&root.text) {
                let d = &local.declaration;
                self.facts.record(
                    self.at(root.range),
                    d.symbol.clone(),
                    d.ty.clone(),
                    Some(d.span),
                    false,
                );
                if qualifier.is_some() {
                    return None;
                }
                return Some(constants::Folded {
                    value: local.constant.clone()?,
                    ty: d.ty.clone(),
                });
            }
            constants::resolve(self.world, self.scope, &mut self.facts, qualifier, name)
        })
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
                constant = self.local_constant(expr);
                if let Some(literal) = &constant {
                    inferred = Some(literal.ty.clone());
                } else {
                    self.facts.error(
                        at,
                        "reed.constant-required",
                        "expected a compile-time constant",
                    );
                }
            } else {
                let initial = self.expr_expected(expr, declared.as_ref());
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
                "reed.initializer-required",
                "this declaration requires an initializer",
            );
        }
        if declared.is_none()
            && let Some(id) = value
            && self.exits(id)
        {
            statements.push(self.nodes.push_stmt(Statement::Expression(id)));
            return true;
        }
        let ty = match declared.or(inferred) {
            None | Some(Type::None | Type::Void | Type::Never) => {
                self.facts.error(at,"reed.type-required","the initializer does not identify a value type. Add a type annotation or a value");
                Type::Error
            },
            Some(ty) => ty,
        };
        if let Some(id) = value {
            self.coerce(id, &ty);
        }
        let constant = constant
            .and_then(|literal| constants::convert(self.world, literal, &ty, at, &mut self.facts));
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
        value.is_some_and(|id| self.exits(id))
    }

    fn assignment(
        &mut self,
        stmt: &ast::Stmt,
        target: &ast::Expr,
        op: &str,
        operator: super::SourceSpan,
        expr: &ast::Expr,
    ) -> Statement {
        let compound = if op == "=" {
            None
        } else {
            let symbol = op.strip_suffix('=').unwrap_or(op);
            expression::binary_operator(symbol).map(|op_kind| op_kind.at(operator))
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
        let value = self.expr_expected(expr, Some(&ty));
        // A diverging receiver has no address. Its evaluation still happens
        // before the index and the right hand side.
        if self.exits(place) && !matches!(self.nodes[place].kind, E::Place(_)) {
            return Statement::Expression(place);
        }
        self.coerce(value, &ty);
        if let Some(operator) = compound
            && !expression::arithmetic(operator.kind, &ty)
            && !matches!(ty, Type::Error | Type::Never)
        {
            self.facts.error(
                operator.span,
                "reed.invalid-compound",
                format!("operator {op} is not available on {}", display(&ty)),
            );
        }
        if let E::Place(Place::Frame) = self.nodes[place].kind
            && let Some(binding) = &self.nodes[place].binding
        {
            self.flow.initialized.insert(binding.symbol.clone());
            self.flow.present.remove(&binding.symbol);
            if let Some(writes) = &mut self.deferred_writes {
                writes.insert(binding.symbol.clone());
            }
        }
        Statement::Assignment {
            span: self.at(stmt.range),
            target: place,
            value,
            compound,
        }
    }
}
