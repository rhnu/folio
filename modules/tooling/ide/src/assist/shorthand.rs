//! Intersect readable values in scope with the call's remaining named slots.
use folio_analysis::{AnalysisView, CompletionCandidate};
use folio_hir::{Argument, ExpressionKind, MemberNamespace, Script, Symbol};
use folio_source::{FileId, TextRange};

use super::{name, symbols};

pub(super) fn retain_values(
    view: &AnalysisView,
    script: &Script,
    file: FileId,
    dot: TextRange,
    items: &mut Vec<CompletionCandidate>,
) {
    let current = |arg: &Argument| {
        arg.label
            .as_ref()
            .is_some_and(|label| label.span.file == file && label.span.range == dot)
    };
    let Some((member, arguments)) = script.expressions().find_map(|(body, expr)| {
        if let ExpressionKind::Call { arguments, .. } = &expr.kind
            && arguments.iter().any(current)
        {
            return symbols::MemberIndex::new(script).call(view, body, expr);
        }
        None
    }) else {
        items.clear();
        return;
    };
    let available: Vec<_> = member
        .parameters
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            !arguments
                .iter()
                .any(|arg| arg.parameter == Some(*index) && !current(arg))
        })
        .map(|(_, parameter)| symbols::parameter_name(view, &member, parameter))
        .collect();
    items.retain(|item| {
        let spelling = item
            .spelling
            .as_deref()
            .unwrap_or_else(|| name(&item.symbol));
        matches!(
            item.symbol,
            Symbol::Local { .. }
                | Symbol::Parameter { .. }
                | Symbol::Form { .. }
                | Symbol::Variant { .. }
                | Symbol::Member {
                    namespace: MemberNamespace::Variable | MemberNamespace::Property,
                    ..
                }
        ) && available.contains(&spelling)
    });
}
