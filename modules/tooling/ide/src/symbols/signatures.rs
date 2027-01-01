//! Select the argument list in the source tree, then use the checked call's
//! declaration-order mapping, including named arguments and default slots.
use folio_hir::{
    Argument, ExpressionKind, MemberFact, MemberKind, ParameterDefault, SourceLanguage, Symbol,
};
use folio_source::FileId;
use rowan::{Language, SyntaxNode};

use super::{
    MemberIndex, SignatureInfo, intrinsic_receiver, parameter_label, signature, source_call,
};
use crate::{IdeSnapshot, presentation};

struct CallSite {
    callee_end: usize,
    argument: usize,
}

/// Only punctuation directly owned by a call delimits its arguments. Nested
/// expressions, strings and comments can all contain their own commas.
fn call_site<L: Language>(
    root: &SyntaxNode<L>,
    byte: usize,
    call: L::Kind,
    trivia: fn(L::Kind) -> bool,
) -> Option<CallSite> {
    let offset = byte.try_into().ok()?;
    if offset > root.text_range().end() {
        return None;
    }
    let mut token = root.token_at_offset(offset).left_biased()?;
    // Trailing trivia can sit just outside an incomplete call at EOF.
    while trivia(token.kind()) || token.text().is_empty() {
        token = token.prev_token()?;
    }
    token
        .parent()?
        .ancestors()
        .filter(|node| node.kind() == call)
        .find_map(|node| {
            let mut argument = 0;
            let mut opened = false;
            for token in node
                .children_with_tokens()
                .filter_map(rowan::NodeOrToken::into_token)
            {
                if usize::from(token.text_range().end()) > byte {
                    break;
                }
                match token.text() {
                    "(" => opened = true,
                    ")" => return None,
                    "," => argument += 1,
                    _ => {},
                }
            }
            if !opened {
                return None;
            }
            let mut name = node.first_child()?.last_token()?;
            // Reed erases parentheses around a callable name during binding.
            while name.text() == ")" || trivia(name.kind()) {
                name = name.prev_token()?;
            }
            Some(CallSite {
                callee_end: usize::from(name.text_range().end()),
                argument,
            })
        })
}

fn active_parameter(index: usize, arguments: &[Argument], count: usize) -> usize {
    if let Some(slot) = arguments.get(index).and_then(|arg| arg.parameter) {
        return slot;
    }
    // An unfinished label or trailing comma need not have a binding yet.
    (0..count)
        .find(|slot| !arguments.iter().any(|arg| arg.parameter == Some(*slot)))
        .unwrap_or_else(|| count.saturating_sub(1))
}

fn parameters(view: &IdeSnapshot, member: &MemberFact, language: SourceLanguage) -> Vec<String> {
    if matches!(member.symbol, Symbol::Intrinsic { .. }) {
        return member
            .parameters
            .iter()
            .map(|param| {
                presentation::typed_parameter(&param.name, &param.ty, &param.default, language)
            })
            .collect();
    }
    // Parameter labels must appear literally in the displayed declaration.
    // Preserve source casing, spacing and defaults, including dependency types.
    if view.analysis.definition_id(member.span).is_some() {
        if let Some(parse) = view.analysis.parse(member.span.file) {
            let root = parse.syntax();
            return member
                .parameters
                .iter()
                .map(|param| {
                    param
                        .span
                        .range
                        .start
                        .try_into()
                        .ok()
                        .and_then(|at| root.token_at_offset(at).right_biased()?.parent())
                        .and_then(|node| {
                            node.ancestors()
                                .find(|n| n.kind() == folio_papyrus::SyntaxKind::Parameter)
                        })
                        .map_or_else(
                            || parameter_label(param),
                            |node| folio_papyrus::declaration_header(&node),
                        )
                })
                .collect();
        }
        return member
            .parameters
            .iter()
            .map(|param| {
                crate::reed::parameter_label(&view.analysis, member, param)
                    .unwrap_or_else(|| parameter_label(param))
            })
            .collect();
    }
    if let Some(external) = presentation::external_member(view, &member.symbol) {
        return external
            .parameters()
            .iter()
            .map(presentation::external_parameter)
            .collect();
    }
    member.parameters.iter().map(parameter_label).collect()
}

/// Finds the innermost argument list containing the insertion point.
pub fn signature_help(view: &IdeSnapshot, file: FileId, byte: usize) -> Option<SignatureInfo> {
    let language = view.analysis.language(file)?;
    let site = match language {
        SourceLanguage::Reed => {
            use folio_reed::SyntaxKind as K;
            call_site(
                &view.analysis.reed_parse(file)?.syntax(),
                byte,
                K::CallExpr,
                K::is_trivia,
            )?
        },
        SourceLanguage::Papyrus(_) => {
            use folio_papyrus::SyntaxKind as K;
            call_site(
                &view.analysis.parse(file)?.syntax(),
                byte,
                K::CallExpr,
                K::is_trivia,
            )?
        },
    };
    let script = view
        .analysis
        .script_at(file, site.callee_end.checked_sub(1)?)?;
    let (body, call, target) = script.expressions().find_map(|(body, fact)| {
        let ExpressionKind::Call {
            callee,
            target: Some(target),
            ..
        } = &fact.kind
        else {
            return None;
        };
        let span = body[*callee].span;
        (span.file == file && span.range.end == site.callee_end && source_call(body, fact))
            .then_some((body, fact, target))
    })?;
    let (member, arguments) = MemberIndex::new(&script).call(&view.analysis, body, call)?;
    let index = site.argument + usize::from(super::extension_call(body, call));
    let active_parameter = active_parameter(index, arguments, member.parameters.len());
    let specialized = target
        .parameters
        .first()
        .filter(|_| language == SourceLanguage::Reed)
        .and_then(|first| {
            crate::reed::calls::specialized_signature(view.analysis(), member.span, first)
        });
    let mut hover = if let Symbol::Intrinsic { name } = &member.symbol {
        presentation::intrinsic_in(name, intrinsic_receiver(body, &target.dispatch), language)
    } else {
        crate::hover_symbol(view, &member.symbol)
    };
    if language == SourceLanguage::Reed
        && specialized.is_none()
        && let Some(item) = &mut hover
    {
        crate::reed::at_use(item, view.analysis(), &call.ty, None);
    }
    let documentation = hover.as_ref().and_then(|hover| {
        let mut parts = hover.documentation.iter().cloned().collect::<Vec<_>>();
        if matches!(member.kind, MemberKind::UnknownCallable { .. })
            || member
                .parameters
                .iter()
                .any(|p| p.default == ParameterDefault::Unknown)
        {
            parts.extend(hover.details.iter().cloned());
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    });
    let type_info = hover.as_mut().and_then(|h| h.type_info.take());
    let (label, parameters) = specialized
        .or_else(|| crate::reed::event_signature(view.analysis(), &member))
        .unwrap_or_else(|| {
            (
                hover.map_or_else(|| signature(&member), |hover| hover.declaration),
                parameters(view, &member, language),
            )
        });
    Some(SignatureInfo {
        type_info,
        documentation,
        symbol: Some(member.symbol.clone()),
        label,
        parameters,
        active_parameter,
    })
}

#[cfg(test)]
mod tests;
