//! Collect selected scripts, source signatures and declaration facts before binding.
use folio_papyrus::LocatedDeclaration;

use super::{
    AnalysisCancelled, AnalysisView, Arc, BTreeMap, Declaration, DeclarationFact, HirMemberKind,
    MemberFact, MemberInfo, NameRef, ParameterFact, RelatedLocation, Script, ScriptInfo,
    SourceSpan, StateFact, Symbol, SyntaxKind, SyntaxNode, UnitAnalysis, WorkingAnalysis, World,
    diagnostic, enclosing_name, key, member_from_source, name_token, source_declaration_node,
    token_span,
};

/// Collect source scripts before the next analysis phase.
pub(super) fn collect_source_scripts(
    view: &AnalysisView,
    cancelled: &dyn Fn() -> bool,
    analysis: &mut WorkingAnalysis,
    world: &mut World,
    roots: &mut BTreeMap<super::OwnerId, String>,
) -> Result<(), AnalysisCancelled> {
    for file in view.file_ids() {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        if view.language(file) == Some(crate::SourceLanguage::Reed) {
            continue;
        }
        let owner = super::OwnerId::papyrus(file);
        analysis.index.link(
            owner,
            SourceSpan {
                file,
                range: folio_source::TextRange {
                    start: 0,
                    end: view.text(file).map_or(0, str::len),
                },
            },
        );
        let mut file_analysis = UnitAnalysis {
            prior: None,
            script: Script {
                dialect: view.dialect(file).expect("source file has a dialect"),
                ..Script::default()
            },
            diagnostics: Vec::new(),
        };
        if super::reuse::attach(view, owner, &mut file_analysis, world, roots) {
            analysis.units.insert(owner, file_analysis);
            continue;
        }
        if let Some(parse) = view.parse(file) {
            for error in &parse.errors {
                file_analysis.diagnostics.push(diagnostic(
                    "papyrus.syntax",
                    error.message.clone(),
                    SourceSpan {
                        file,
                        range: error.range,
                    },
                ));
            }
        }
        if let Some(located) = view.located_declarations(file) {
            for item in located.iter() {
                if let Declaration::Script {
                    name,
                    parent,
                    flags,
                } = &item.declaration
                {
                    file_analysis.script.flags.clone_from(flags);
                    let node = source_declaration_node(view, file, item.range);
                    let name_span = file_analysis.collect_header(
                        node.as_ref(),
                        SourceSpan {
                            file,
                            range: item.range,
                        },
                        name,
                        parent.as_deref(),
                    );
                    if let Some(previous) = world.scripts.sources.get(&key(name)) {
                        let mut error = diagnostic(
                            "semantic.duplicate-script",
                            format!("duplicate script {name}"),
                            name_span,
                        );
                        if let Some(location) = previous.definition {
                            error.related.push(RelatedLocation {
                                span: location,
                                message: "previous script".into(),
                            });
                        }
                        file_analysis.diagnostics.push(error);
                    } else {
                        roots.insert(owner, key(name));
                        world.scripts.sources.insert(
                            key(name),
                            Arc::new(ScriptInfo {
                                dialect: file_analysis.script.dialect,
                                name: name.clone(),
                                parent: parent.clone(),
                                definition: Some(name_span),
                                members: super::MemberTable::default(),
                                state_names: BTreeMap::new(),
                                nullability: BTreeMap::new(),
                                states: BTreeMap::new(),
                            }),
                        );
                    }
                    break;
                }
            }
        }
        analysis.units.insert(owner, file_analysis);
    }
    Ok(())
}

/// Reopened blocks contribute to one runtime state, keeping its first source location.
fn collect_state(states: &mut Vec<StateFact>, name: &str, flags: &[String], span: SourceSpan) {
    let auto = flags.iter().any(|flag| flag.eq_ignore_ascii_case("auto"));
    if let Some(state) = states
        .iter_mut()
        .find(|state| state.name.eq_ignore_ascii_case(name))
    {
        state.auto |= auto;
    } else {
        states.push(StateFact {
            name: name.to_owned(),
            auto,
            span,
        });
    }
}

/// Collect source members before the next analysis phase.
pub(super) fn collect_source_members(
    view: &AnalysisView,
    cancelled: &dyn Fn() -> bool,
    analysis: &mut WorkingAnalysis,
    world: &mut World,
    roots: &BTreeMap<super::OwnerId, String>,
) -> Result<(), AnalysisCancelled> {
    // Source member signatures are collected before bodies to support mutual calls.
    for (&owner, script_key) in roots {
        let file = owner.file;
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        let file_analysis = analysis
            .units
            .get_mut(&owner)
            .expect("roots only contains initialized source files");
        if file_analysis.prior.is_some() {
            continue;
        }
        let Some(located) = view.located_declarations(file) else {
            continue;
        };
        let info = world
            .scripts
            .sources
            .get_mut(script_key)
            .expect("selected source has a signature");
        let script = Arc::make_mut(info);
        for item in located.iter() {
            if cancelled() {
                return Err(AnalysisCancelled);
            }
            match &item.declaration {
                Declaration::State { name, flags } => {
                    let location = source_declaration_node(view, file, item.range)
                        .and_then(|node| name_token(&node, &["auto", "state"]))
                        .map_or(
                            SourceSpan {
                                file,
                                range: item.range,
                            },
                            |token| token_span(file, &token),
                        );
                    if !script
                        .state_names
                        .keys()
                        .any(|s| s.eq_ignore_ascii_case(name))
                    {
                        script.state_names.insert(name.clone(), Some(location));
                    }
                    file_analysis.script.declarations.push(DeclarationFact {
                        symbol: Symbol::State {
                            script: script.name.clone(),
                            name: name.clone(),
                        },
                        ty: super::Type::Void,
                        span: location,
                    });
                    collect_state(
                        &mut file_analysis.script.states,
                        name,
                        flags,
                        SourceSpan {
                            file,
                            range: item.range,
                        },
                    );
                    continue;
                },
                Declaration::Script { .. } | Declaration::Import { .. } => continue,
                _ => {},
            }
            let Some(node) = source_declaration_node(view, file, item.range) else {
                continue;
            };
            if let Some(member) = member_from_source(file, &node, &item.declaration, script.dialect)
            {
                if let Some(property) = enclosing_name(&node, SyntaxKind::PropertyDecl, "property")
                {
                    let mut accessor = source_member_fact(&node, item, &script.name, &member);
                    accessor.symbol = Symbol::PropertyAccessor {
                        script: script.name.clone(),
                        property,
                        name: member.name,
                    };
                    file_analysis.push_member(&node, accessor, &mut world.signature_owners);
                    continue;
                }
                register_source_member(
                    script,
                    file_analysis,
                    &mut world.signature_owners,
                    &node,
                    item,
                    member,
                );
            }
        }
    }
    Ok(())
}

fn register_source_member(
    script: &mut ScriptInfo,
    file_analysis: &mut UnitAnalysis,
    signature_owners: &mut super::HashMap<SourceSpan, SourceSpan>,
    node: &SyntaxNode,
    declaration: &LocatedDeclaration,
    member: MemberInfo,
) {
    let member_key = key(&member.name);
    let state = enclosing_name(node, SyntaxKind::StateDecl, "state");
    let previous = match &state {
        Some(state) => script
            .states
            .get(&key(state))
            .and_then(|members| members.get(&member_key)),
        None => script
            .members
            .in_namespace(member.kind.namespace())
            .get(&member_key),
    };
    if let Some(previous) = previous {
        let at = member
            .definition
            .expect("source members retain declaration spans");
        let mut error = diagnostic(
            "semantic.duplicate-member",
            format!("duplicate member {}", member.name),
            at,
        );
        if let Some(location) = previous.definition {
            signature_owners.insert(at, location);
            error.related.push(RelatedLocation {
                span: location,
                message: "previous member".into(),
            });
        }
        file_analysis.diagnostics.push(error);
        return;
    }
    file_analysis.script.declarations.push(DeclarationFact {
        symbol: if let Some(state) = &state {
            Symbol::StateMember {
                script: script.name.clone(),
                state: state.clone(),
                name: member.name.clone(),
            }
        } else {
            Symbol::Member {
                namespace: member.kind.namespace(),
                script: script.name.clone(),
                name: member.name.clone(),
            }
        },
        ty: member.ty.clone(),
        span: member
            .definition
            .expect("source members retain declaration spans"),
    });
    file_analysis.push_member(
        node,
        source_member_fact(node, declaration, &script.name, &member),
        signature_owners,
    );
    if let Some(state) = state {
        script
            .states
            .entry(key(&state))
            .or_default()
            .insert(member_key, member);
    } else {
        script.members.insert(member_key, member);
    }
}

impl UnitAnalysis {
    pub(super) fn source_script(&self) -> &Script { self.prior.as_deref().unwrap_or(&self.script) }

    /// Use the same declaration node for header documentation and both name locations.
    fn collect_header(
        &mut self,
        node: Option<&SyntaxNode>,
        header: SourceSpan,
        name: &str,
        parent: Option<&str>,
    ) -> SourceSpan {
        self.script.documentation = node
            .and_then(folio_papyrus::declaration_documentation)
            .map(Arc::from);
        let name_span = node
            .and_then(|node| name_token(node, &["scriptname"]))
            .map_or(header, |token| token_span(header.file, &token));
        self.script.name = Some(NameRef {
            text: name.to_owned(),
            span: name_span,
        });
        if let Some(parent) = parent {
            let span = node
                .and_then(|node| {
                    node.children_with_tokens()
                        .filter_map(rowan::NodeOrToken::into_token)
                        .filter(|token| token.kind() == SyntaxKind::Ident)
                        .find(|token| token.text().eq_ignore_ascii_case(parent))
                })
                .map_or(name_span, |token| token_span(header.file, &token));
            self.script.parent = Some(NameRef {
                text: parent.to_owned(),
                span,
            });
        }
        name_span
    }

    fn push_member(
        &mut self,
        node: &SyntaxNode,
        member: MemberFact,
        signature_owners: &mut super::HashMap<SourceSpan, SourceSpan>,
    ) {
        // Named arguments are part of the signature even when the consumer
        // compiles a patch without binding the declaring member's body.
        if member.parameters.len() > 1 {
            let mut parameters = BTreeMap::new();
            for parameter in &member.parameters {
                let first = parameters
                    .entry(key(&parameter.name))
                    .or_insert(parameter.span);
                if *first != parameter.span {
                    let mut error = diagnostic(
                        "semantic.duplicate-parameter",
                        format!("duplicate parameter {}", parameter.name),
                        parameter.span,
                    );
                    error.related.push(RelatedLocation {
                        span: *first,
                        message: "previous parameter".into(),
                    });
                    signature_owners.insert(parameter.span, member.span);
                    self.diagnostics.push(error);
                }
            }
        }
        if let Some(text) = folio_papyrus::declaration_documentation(node) {
            Arc::make_mut(&mut self.script.member_documentation)
                .insert((member.span, member.kind.namespace()), text);
        }
        self.script.members_mut().push(member);
    }
}

/// Preserve the source member shape and origin independently of signature indexing.
fn source_member_fact(
    node: &SyntaxNode,
    declaration: &LocatedDeclaration,
    script_name: &str,
    member: &MemberInfo,
) -> MemberFact {
    let source_symbol = if let Some(state) = enclosing_name(node, SyntaxKind::StateDecl, "state") {
        Symbol::StateMember {
            script: script_name.to_owned(),
            state,
            name: member.name.clone(),
        }
    } else {
        Symbol::Member {
            namespace: member.kind.namespace(),
            script: script_name.to_owned(),
            name: member.name.clone(),
        }
    };
    let (kind, flags) = source_member_shape(&declaration.declaration);
    let span = member
        .definition
        .expect("source members retain declaration spans");
    MemberFact {
        symbol: source_symbol,
        kind,
        ty: member.ty.clone(),
        parameters: parameter_facts(member, |index| SourceSpan {
            file: span.file,
            range: declaration.parameter_name_ranges[index],
        }),
        flags,
        initial_literal: declaration.initializer.clone(),
        span,
    }
}

/// Convert source declaration metadata into the shared HIR member shape.
fn source_member_shape(declaration: &Declaration) -> (HirMemberKind, Vec<String>) {
    match declaration {
        Declaration::Variable { flags, .. } => (HirMemberKind::Variable, flags.clone()),
        Declaration::Property { flags, .. } => {
            let read_only = flags
                .iter()
                .any(|flag| flag.eq_ignore_ascii_case("autoreadonly"));
            (
                HirMemberKind::Property {
                    auto: read_only || flags.iter().any(|flag| flag.eq_ignore_ascii_case("auto")),
                    read_only,
                },
                flags.clone(),
            )
        },
        Declaration::Function { modifiers, .. } | Declaration::Event { modifiers, .. } => (
            HirMemberKind::Function {
                event: matches!(declaration, Declaration::Event { .. }),
                global: modifiers
                    .iter()
                    .any(|flag| flag.eq_ignore_ascii_case("global")),
                native: modifiers
                    .iter()
                    .any(|flag| flag.eq_ignore_ascii_case("native")),
            },
            modifiers.clone(),
        ),
        _ => unreachable!(),
    }
}

pub(super) fn parameter_facts(
    member: &MemberInfo,
    span: impl Fn(usize) -> SourceSpan,
) -> Vec<ParameterFact> {
    member
        .parameters
        .iter()
        .enumerate()
        .map(|(index, (name, ty, default))| ParameterFact {
            name: name.clone(),
            ty: ty.clone(),
            default: default.clone(),
            span: span(index),
        })
        .collect()
}
