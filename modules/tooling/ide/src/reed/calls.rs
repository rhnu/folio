//! Use the resolved call for dispatch and parameter types, while keeping
//! source declarations as navigation targets for every specialization.
use folio_analysis::AnalysisView;
use folio_hir::{ExpressionKind, SourceLanguage, Type};
use folio_reed::{FragmentKind, SyntaxKind as K};
use folio_source::SourceSpan;

use super::{Hover, IdeSnapshot, declaration_node, display_type, fragment_at, spelling};

pub(super) struct Call {
    pub first: Type,
    pub extension: bool,
}

/// Both extension calls and specialized helpers have a first parameter.
pub(super) fn bound(view: &AnalysisView, at: SourceSpan) -> Option<Call> {
    let script = view.script_at(at.file, at.range.start)?;
    script.expressions().find_map(|(body, expr)| {
        let ExpressionKind::Call {
            callee,
            target: Some(target),
            ..
        } = &expr.kind
        else {
            return None;
        };
        if body[*callee].binding.as_ref()?.name.span != at {
            return None;
        }
        Some(Call {
            first: target.parameters.first()?.clone(),
            extension: crate::symbols::extension_call(body, expr),
        })
    })
}

/// A call and its parameter help must use the same concrete signature,
/// including when multiple receiver types share one virtual declaration.
pub(crate) fn specialized_signature(
    view: &AnalysisView,
    at: SourceSpan,
    first: &Type,
) -> Option<(String, Vec<String>)> {
    let member = view.reed_specialized_member(at, first)?;
    let parse = view.reed_parse(at.file)?;
    let node = declaration_node(&parse, at.range)?;
    let list = node
        .children()
        .find(|node| node.kind() == K::ParameterList)?;
    let prefix = view
        .text(at.file)?
        .get(usize::from(node.text_range().start())..usize::from(list.text_range().start()))?;
    let parameters = member
        .parameters
        .iter()
        .map(|param| {
            crate::presentation::typed_parameter(
                crate::symbols::parameter_name(view, &member, param),
                &param.ty,
                &param.default,
                SourceLanguage::Reed,
            )
        })
        .collect::<Vec<_>>();
    let declaration = format!(
        "{prefix}({}): {}",
        parameters.join(", "),
        display_type(&member.ty)
    );
    Some((declaration, parameters))
}

/// An alias can hide the source name. Use the declaration even if this
/// consumer has given its copy of the module helper a new runtime name.
pub(crate) fn describe_extension(view: &IdeSnapshot, item: &mut Hover) {
    let Some(owner) = &item.owner_script else {
        return;
    };
    let Some(name) = item
        .span
        .and_then(|at| spelling(view.analysis(), at))
        .or_else(|| {
            crate::presentation::external_member(view, item.symbol.as_ref()?)
                .map(|member| member.name.as_str())
        })
    else {
        return;
    };
    let source = match item.span.and_then(|at| {
        let parse = view.analysis.reed_parse(at.file)?;
        fragment_at(&parse, at).map(|fragment| fragment.kind)
    }) {
        Some(FragmentKind::Module) => "module function",
        Some(_) => "script global",
        None => "Papyrus global",
    };
    item.details.push(format!(
        "Extension call to {source} {owner}.{name}. The receiver supplies the first argument."
    ));
}
