use super::{K, MAX_NESTING, Parser, SyntaxErrorKind};
use crate::{
    Accessor, Binding, BindingKind, Block, Body, Expr, ExprKind, Fragment, FragmentKind, Function,
    Import, Member, MemberKind, Modifiers, Parameter, Property, TypeRef, Variant, is_modifier,
};

pub(super) fn fragment_keyword(word: &str) -> bool { matches!(word, "script" | "impl" | "module") }

impl Parser<'_> {
    pub(super) fn fragments(&mut self) -> Vec<Fragment> {
        let mut fragments = Vec::new();
        let mut file_scope = false;
        while self.current().is_some() {
            let start = self.start();
            let checkpoint = self.mark();
            let modifiers = self.modifiers();
            let (kind, node) = match self.text() {
                "script" => (FragmentKind::Script, K::ScriptDecl),
                "impl" => (FragmentKind::Impl, K::ImplDecl),
                "module" => (FragmentKind::Module, K::ModuleDecl),
                _ => {
                    self.unexpected("expected a script, impl or module declaration");
                    continue;
                },
            };
            self.wrap(checkpoint, node);
            self.bump();
            let name = self.name("expected a declaration name");
            let parent = if kind == FragmentKind::Script && self.eat(K::Colon) {
                Some(self.name("expected a parent script"))
            } else {
                None
            };
            let file_scoped = self.eat(K::Semicolon);
            if file_scope || (file_scoped && !fragments.is_empty()) {
                self.report(
                    SyntaxErrorKind::MixedScopes,
                    self.range(start),
                    "a file-scoped declaration must be the only declaration in its file",
                );
            }
            file_scope |= file_scoped;
            if !file_scoped {
                self.expect(K::LBrace, "expected '{' or ';' after declaration");
            }
            let mut imports = Vec::new();
            let mut members = Vec::new();
            while self.current().is_some()
                && !self.at(K::RBrace)
                && !fragment_keyword(self.declaration_word())
            {
                if self.text() == "import" {
                    self.import(&mut imports);
                } else if let Some(member) = self.member() {
                    members.push(member);
                }
            }
            let mut range = self.range(start);
            if !file_scoped {
                self.expect(K::RBrace, "expected '}' after declaration");
                range = self.range(start);
            } else if self.current().is_none() {
                self.trivia();
                range.end = self.source.len();
            }
            self.finish();
            fragments.push(Fragment {
                kind,
                name,
                parent,
                file_scoped,
                modifiers,
                imports,
                members,
                range,
            });
        }
        fragments
    }

    /// Recognize a sibling even when a preceding block's closing brace is missing.
    fn declaration_word(&self) -> &str {
        let mut words = self.significant().peekable();
        while let Some(token) = words.next() {
            let word = token.text(self.source);
            if token.kind == K::At {
                words.next_if(|name| name.kind == K::Ident);
            } else if !is_modifier(word) {
                return word;
            }
        }
        ""
    }

    fn modifiers(&mut self) -> Modifiers {
        let mut result = Modifiers::default();
        loop {
            if self.at(K::At) {
                self.begin(K::Annotation);
                self.bump();
                if self.at(K::Ident) {
                    result.annotations.push(self.word());
                } else {
                    self.missing("expected annotation name");
                }
                self.finish();
            } else if is_modifier(self.text()) {
                result.keywords.push(self.word());
            } else {
                return result;
            }
        }
    }

    fn import(&mut self, imports: &mut Vec<Import>) {
        let start = self.start();
        self.begin(K::ImportDecl);
        self.bump();
        // Contextual so an owner named `extension` can still be imported.
        let extension = self.text() == "extension"
            && self
                .significant()
                .nth(1)
                .is_some_and(|t| t.kind == K::Ident && t.text(self.source) != "as");
        if extension {
            self.begin(K::ExtensionModifier);
            self.bump();
            self.finish();
        }
        let owner = self.name("expected an import path");
        let qualified = self.eat(K::Dot);
        if qualified && self.at(K::LBrace) {
            self.begin(K::ImportGroup);
            self.bump();
            loop {
                let start = self.start();
                let member = self.name("expected an imported member");
                let alias = self.import_alias();
                if !member.text.is_empty() {
                    imports.push(Import {
                        extension,
                        path: vec![owner.clone(), member],
                        alias,
                        range: self.range(start),
                    });
                }
                if !self.eat(K::Comma) || self.at(K::RBrace) {
                    break;
                }
            }
            self.expect(K::RBrace, "expected '}' after imported members");
            self.finish();
            self.expect(K::Semicolon, "expected ';' after import");
        } else {
            let mut path = vec![owner];
            if qualified {
                path.push(self.name("expected name after '.'"));
                while self.eat(K::Dot) {
                    path.push(self.name("expected name after '.'"));
                }
            }
            let alias = self.import_alias();
            self.expect(K::Semicolon, "expected ';' after import");
            imports.push(Import {
                extension,
                path,
                alias,
                range: self.range(start),
            });
        }
        self.finish();
    }

    fn import_alias(&mut self) -> Option<crate::Name> {
        self.eat_word("as")
            .then(|| self.name("expected import alias"))
    }

    fn member(&mut self) -> Option<Member> {
        let start = self.start();
        let checkpoint = self.mark();
        let modifiers = self.modifiers();
        let keyword = self.text();
        let node = match keyword {
            "fn" => K::FunctionDecl,
            "event" => K::EventDecl,
            "property" => K::PropertyDecl,
            "state" => K::StateDecl,
            "enum" | "flags" => K::EnumDecl,
            "form" => K::FormDecl,
            "var" | "let" | "const" => K::BindingDecl,
            _ => {
                if self.at(K::RBrace) {
                    self.missing("expected a member after modifiers");
                } else {
                    self.unexpected("expected a member declaration");
                }
                return None;
            },
        };
        self.wrap(checkpoint, node);
        self.bump();
        let name = self.name("expected member name");
        let kind = match node {
            K::FunctionDecl => MemberKind::Function(self.function(false, modifiers.has("native"))),
            K::EventDecl => MemberKind::Event(self.function(true, modifiers.has("native"))),
            K::PropertyDecl => MemberKind::Property(self.property()),
            K::StateDecl => MemberKind::State(self.state()),
            K::EnumDecl => self.enumeration(keyword == "flags"),
            K::FormDecl => self.form(),
            _ => {
                let binding = self.binding(keyword, MAX_NESTING);
                self.expect(K::Semicolon, "expected ';' after binding");
                MemberKind::Binding(binding)
            },
        };
        self.finish();
        Some(Member {
            name,
            modifiers,
            kind,
            range: self.range(start),
        })
    }

    fn enumeration(&mut self, flags: bool) -> MemberKind {
        self.expect(K::Colon, "expected ':' after enumeration name");
        let base = self.type_ref(true);
        let mut variants = Vec::new();
        if self.expect(K::LBrace, "expected '{' before variants") {
            if self.at(K::RBrace) {
                self.missing("expected an enumeration variant");
            }
            while self.current().is_some() && !self.at(K::RBrace) {
                self.begin(K::Variant);
                let name = self.name("expected variant name");
                self.expect(K::Equals, "expected '=' after variant name");
                let value = self.expression(MAX_NESTING);
                self.finish();
                variants.push(Variant { name, value });
                if !self.eat(K::Comma) {
                    break;
                }
            }
            self.expect(K::RBrace, "expected '}' after variants");
        }
        MemberKind::Enum {
            flags,
            base,
            variants,
        }
    }

    fn form(&mut self) -> MemberKind {
        self.expect(K::Colon, "expected ':' after form name");
        let ty = self.type_ref(true);
        self.expect(K::Equals, "expected '=' before plugin");
        let plugin = self.expression(MAX_NESTING);
        self.expect(K::At, "expected '@' before form ID");
        let id = self.expression(MAX_NESTING);
        self.expect(K::Semicolon, "expected ';' after form reference");
        MemberKind::Form { ty, plugin, id }
    }

    fn state(&mut self) -> Vec<Member> {
        let mut members = Vec::new();
        if !self.expect(K::LBrace, "expected '{' after state name") {
            return members;
        }
        while self.current().is_some() && !self.at(K::RBrace) {
            if !matches!(self.declaration_word(), "fn" | "event") {
                break;
            }
            if let Some(member) = self.member() {
                members.push(member);
            }
        }
        self.expect(K::RBrace, "expected '}' after state functions and events");
        members
    }

    fn function(&mut self, event: bool, native: bool) -> Function {
        self.begin(K::ParameterList);
        let mut parameters = Vec::new();
        if self.expect(K::LParen, "expected '(' before parameters") {
            while self.current().is_some() && !self.at(K::RParen) {
                let start = self.start();
                self.begin(K::Parameter);
                let name = self.name("expected parameter name");
                let ty = if event && !self.at(K::Colon) {
                    None
                } else {
                    self.expect(K::Colon, "expected ':' after parameter name");
                    Some(self.type_ref(true))
                };
                let default = self.eat(K::Equals).then(|| self.expression(MAX_NESTING));
                self.finish();
                parameters.push(Parameter {
                    name,
                    ty,
                    default,
                    range: self.range(start),
                });
                if !self.eat(K::Comma) {
                    break;
                }
            }
            self.expect(K::RParen, "expected ')' after parameters");
        }
        self.finish();
        let return_type = self.eat(K::Colon).then(|| self.type_ref(true));
        let body = if event && self.eat(K::Equals) {
            let name = if self.at(K::String) || self.at(K::UnclosedString) {
                self.begin(K::LiteralExpr);
                let token = self.word();
                self.finish();
                Expr {
                    kind: ExprKind::Literal(token.text),
                    range: token.range,
                }
            } else {
                Expr {
                    kind: ExprKind::Error,
                    range: self.missing("expected a string literal for the event name"),
                }
            };
            self.expect(K::Semicolon, "expected ';' after event name");
            Body::EventName(name)
        } else if !native && return_type.is_none() && self.at(K::Semicolon) {
            // The source ends in a single token, but the implementation must
            // participate in dispatch and lowering like any other block.
            let start = self.start();
            self.bump();
            Body::Block(Block {
                statements: Vec::new(),
                tail: None,
                range: self.range(start),
            })
        } else {
            let body = self.body();
            if !native
                && return_type.is_none()
                && let Body::Block(block) = &body
                && block.statements.is_empty()
                && block.tail.is_none()
                && self.source[block.range.start..block.range.end]
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .is_some_and(|inside| inside.trim().is_empty())
            {
                self.report(
                    SyntaxErrorKind::Unexpected,
                    block.range,
                    "write ';' for an empty function or event implementation",
                );
            }
            body
        };
        Function {
            parameters,
            return_type,
            body,
        }
    }

    fn body(&mut self) -> Body {
        if self.eat(K::Arrow) {
            let expr = self.expression(MAX_NESTING);
            self.expect(K::Semicolon, "expected ';' after expression body");
            Body::Expr(expr)
        } else if self.at(K::LBrace) {
            Body::Block(self.block(MAX_NESTING))
        } else {
            self.expect(K::Semicolon, "expected block, '=>' or ';'");
            Body::Declaration
        }
    }

    pub(super) fn type_ref(&mut self, allow_array: bool) -> TypeRef {
        let start = self.start();
        self.begin(K::TypeRef);
        let name = self.name("expected type name");
        let array = allow_array
            && self.at(K::LBracket)
            && self
                .significant()
                .nth(1)
                .is_some_and(|token| token.kind == K::RBracket);
        if array {
            self.bump();
            self.bump();
        }
        let nullable = self.eat(K::Question);
        self.finish();
        TypeRef {
            name,
            array,
            nullable,
            range: self.range(start),
        }
    }

    pub(super) fn binding(&mut self, keyword: &str, remaining: usize) -> Binding {
        let kind = match keyword {
            "let" => BindingKind::Let,
            "const" => BindingKind::Const,
            _ => BindingKind::Var,
        };
        let ty = self.eat(K::Colon).then(|| self.type_ref(true));
        let initializer = self.eat(K::Equals).then(|| self.expression(remaining));
        Binding {
            kind,
            ty,
            initializer,
        }
    }

    fn property(&mut self) -> Property {
        self.expect(K::Colon, "expected ':' after property name");
        let ty = self.type_ref(true);
        let initializer = self.eat(K::Equals).then(|| self.expression(MAX_NESTING));
        let mut accessors = Vec::new();
        let mut computed = None;
        if self.eat(K::LBrace) {
            while matches!(self.declaration_word(), "get" | "set") {
                accessors.push(self.accessor());
            }
            self.expect(K::RBrace, "expected '}' after accessors");
        } else {
            if initializer.is_none() && self.eat(K::Arrow) {
                computed = Some(self.expression(MAX_NESTING));
            }
            self.expect(
                K::Semicolon,
                "expected ';' or accessor block after property",
            );
        }
        Property {
            ty,
            initializer,
            computed,
            accessors,
        }
    }

    fn accessor(&mut self) -> Accessor {
        let start = self.start();
        self.begin(K::Accessor);
        let modifiers = self.modifiers();
        let name = self.word();
        let mut parameter = None;
        if self.eat(K::LParen) {
            if name.text == "set" {
                parameter = Some(self.name("expected setter parameter"));
            }
            self.expect(K::RParen, "expected ')' in accessor");
        }
        let body = self.body();
        self.finish();
        Accessor {
            name,
            modifiers,
            parameter,
            body,
            range: self.range(start),
        }
    }
}
