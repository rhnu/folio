//! Known CK clocks, propagated over resolved Reed calls. A native flag by
//! itself says nothing about suspension. Only a matching Utility API counts.
use std::collections::{BTreeSet, HashMap, HashSet};

use folio_analysis::{AnalysisCancelled, AnalysisView};
use folio_format_declarations::MemberData;
use folio_hir::{Dispatch, ExpressionKind, MemberKind, SourceLanguage, Symbol, Type};
use folio_source::SourceSpan;

use crate::IdeSnapshot;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Clock {
    Real,
    Menu,
    Game,
}

impl Clock {
    fn name(self) -> &'static str {
        match self {
            Self::Real => "Wait",
            Self::Menu => "WaitMenuMode",
            Self::Game => "WaitGameTime",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Real => {
                "Utility.Wait can suspend execution. Its timer counts real seconds outside menu mode."
            },
            Self::Menu => {
                "Utility.WaitMenuMode can suspend execution. Its timer counts real seconds even in menu mode."
            },
            Self::Game => {
                "Utility.WaitGameTime can suspend execution. Its timer counts in-game hours."
            },
        }
    }

    fn available(self, view: &AnalysisView) -> bool {
        if let Some(script) = view.script("Utility") {
            return script.members.iter().any(|member| {
                matches!(&member.symbol, Symbol::Member { name, .. } if name == self.name())
                    && member.kind
                        == MemberKind::Function {
                            global: true,
                            native: true,
                            event: false,
                        }
                    && member.ty == Type::Void
                    && matches!(&member.parameters[..], [arg] if arg.ty == Type::Float)
            });
        }
        view.external_script("Utility").is_some_and(|script| {
            script.members.iter().any(|member| {
                member.name == self.name()
                    && matches!(&member.data, MemberData::Function {
                    global: true, native: true, return_type: None, parameters, ..
                } if matches!(&parameters[..], [arg] if arg.ty.eq_ignore_ascii_case("Float")))
            })
        })
    }
}

#[derive(Default)]
pub(super) struct Waits {
    /// Physical declaration and callee name spans, plus complete call spans
    /// for relating ordered MIR instructions to their original source.
    pub(super) sites: HashMap<SourceSpan, BTreeSet<Clock>>,
}

struct Call {
    caller: SourceSpan,
    name: SourceSpan,
    expression: SourceSpan,
}

impl Waits {
    pub(super) fn build(view: &IdeSnapshot) -> Result<Self, AnalysisCancelled> {
        let clocks = [Clock::Real, Clock::Menu, Clock::Game]
            .into_iter()
            .filter(|clock| clock.available(view.analysis()))
            .collect::<Vec<_>>();
        let mut result = Self::default();
        if clocks.is_empty() {
            return Ok(result);
        }
        let mut seen = HashSet::new();
        let mut users = HashMap::<SourceSpan, Vec<Call>>::new();
        let mut pending = Vec::new();
        for file in view.analysis.file_ids() {
            if view.is_cancelled() {
                return Err(AnalysisCancelled);
            }
            if view.analysis.language(file) != Some(SourceLanguage::Reed) {
                continue;
            }
            for script in view.analysis.owners_in_file(file) {
                for body in &script.bodies {
                    let caller = script.members[body.member.0].span;
                    if script.module_helpers.contains(&body.member) || !seen.insert(caller) {
                        continue;
                    }
                    for expr in body.nodes.expressions() {
                        if view.is_cancelled() {
                            return Err(AnalysisCancelled);
                        }
                        let ExpressionKind::Call {
                            callee,
                            target: Some(target),
                            ..
                        } = &expr.kind
                        else {
                            continue;
                        };
                        let Some(binding) = &body[*callee].binding else {
                            continue;
                        };
                        let call = Call {
                            caller,
                            name: binding.name.span,
                            expression: expr.span,
                        };
                        if matches!(&target.dispatch, Dispatch::Global { script } if script == "Utility")
                            && let Some(&clock) =
                                clocks.iter().find(|clock| clock.name() == target.name)
                        {
                            result.record(&call, clock, &mut pending);
                        } else if let Some(declaration) = binding.definition {
                            users.entry(declaration).or_default().push(call);
                        }
                    }
                }
            }
        }
        // Each (declaration, clock) enters the worklist once, even in a cycle.
        while let Some((callee, clock)) = pending.pop() {
            if view.is_cancelled() {
                return Err(AnalysisCancelled);
            }
            if let Some(calls) = users.get(&callee) {
                for call in calls {
                    result.record(call, clock, &mut pending);
                }
            }
        }
        Ok(result)
    }

    fn record(&mut self, call: &Call, clock: Clock, pending: &mut Vec<(SourceSpan, Clock)>) {
        self.sites.entry(call.name).or_default().insert(clock);
        self.sites.entry(call.expression).or_default().insert(clock);
        if self.sites.entry(call.caller).or_default().insert(clock) {
            pending.push((call.caller, clock));
        }
    }
}
