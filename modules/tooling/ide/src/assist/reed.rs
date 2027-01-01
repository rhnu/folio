//! Reed completions use source syntax, checked receivers and fragment-local scopes.
use folio_analysis::{AnalysisView, SourceLanguage};
use folio_hir::Type;
use folio_source::{FileId, TextRange};

use super::{
    Cancellation, CompletionItem, checkpoint, identifier_range, present_candidates, shorthand,
};

/// Keep completion active inside interpolation expressions but not their surrounding text.
fn code_offset(parse: &folio_reed::Parse, byte: usize) -> Option<rowan::TextSize> {
    use folio_reed::SyntaxKind as K;
    let offset = byte.try_into().ok()?;
    if let Some(token) = parse.syntax().token_at_offset(offset).right_biased()
        && matches!(
            token.kind(),
            K::String
                | K::StringChunk
                | K::InterpolationEnd
                | K::UnclosedString
                | K::Comment
                | K::UnclosedComment
        )
    {
        return None;
    }
    Some(offset)
}

/// Binding a bare name preserves only its identifier span, even when the
/// receiver is parenthesized. Other expressions keep their enclosing range.
fn parenthesized_name_end(parse: &folio_reed::Parse, end: usize) -> Option<usize> {
    use folio_reed::SyntaxKind as K;
    let token = parse
        .syntax()
        .token_at_offset(end.try_into().ok()?)
        .left_biased()?;
    let mut node = token
        .parent()
        .filter(|parent| parent.kind() == K::ParenExpr)?;
    while node.kind() == K::ParenExpr {
        node = node.first_child()?;
    }
    (node.kind() == K::NameExpr).then(|| usize::from(node.text_range().end()))
}

/// Use the checker's lexical scopes, including imports local to this particular impl.
pub(super) fn completion(
    view: &AnalysisView,
    file: FileId,
    byte: usize,
    text: &str,
    parse: &folio_reed::Parse,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<CompletionItem>, folio_analysis::AnalysisCancelled> {
    let Some(offset) = code_offset(parse, byte) else {
        return Ok(Vec::new());
    };
    view.try_warm_semantics(cancelled)?;
    let replacement = identifier_range(text, byte);
    let prefix = &text[replacement.start..byte];
    let mut cancellation = Cancellation::new(cancelled);
    if let Some(items) =
        crate::events::state_completion(view, file, parse, replacement, prefix, cancelled)?
    {
        return Ok(items);
    }
    let before = text[..replacement.start].trim_end();
    let shorthand = parse.shorthand_dot(replacement.start);
    let receiver_end = before
        .strip_suffix("?.")
        .or_else(|| before.strip_suffix('.').filter(|s| !s.ends_with('.')))
        .filter(|_| shorthand.is_none())
        .map(|source| source.trim_end().len());
    if annotation(parse, before) {
        let mut items = Vec::new();
        add_words(
            &mut items,
            ["conditional", "editor", "hidden", "unmangled"],
            "Reed annotation",
            prefix,
            replacement,
        );
        return Ok(items);
    }
    let script = view.script_at(file, byte);
    let receiver = receiver_end.and_then(|end| {
        let end = parenthesized_name_end(parse, end).unwrap_or(end);
        script
            .as_ref()?
            .expressions()
            .filter(|(_, fact)| fact.span.file == file && fact.span.range.end == end)
            .min_by_key(|(_, fact)| fact.span.range.start)
            .map(|(_, fact)| fact)
    });
    let mut candidates = view.completion_candidates(file, byte, receiver, prefix, cancelled)?;
    if let Some(dot) = &shorthand {
        let Some(script) = script.as_ref() else {
            return Ok(Vec::new());
        };
        shorthand::retain_values(
            view,
            script,
            file,
            crate::reed::token_range(dot),
            &mut candidates,
        );
    }
    refine_bound_candidate(view, file, replacement, &mut candidates);
    // Completion sees the source before `?.`, while the call binds to the guarded value.
    let receiver = receiver.map(|fact| match &fact.ty {
        Type::Nullable(ty) => ty.as_ref(),
        ty => ty,
    });
    let mut result = present_candidates(
        candidates,
        SourceLanguage::Reed,
        receiver.map(|ty| (ty, SourceLanguage::Reed)),
        replacement,
        &mut cancellation,
    )?;
    if receiver_end.is_some()
        && "Reversed".starts_with(prefix)
        && let Ok(end) = before.len().try_into()
        && let Some(dot) = parse.syntax().token_at_offset(end).left_biased()
        && let Some(item) = reversed(&dot, receiver, text, replacement)
    {
        result.push(item);
    } else if shorthand.is_none() && receiver_end.is_none() {
        words(
            &mut result,
            parse,
            offset,
            prefix,
            replacement,
            view.reed_skse(),
        );
    }
    result.sort_by(|a, b| a.label.cmp(&b.label));
    checkpoint(cancelled)?;
    Ok(result)
}

/// Exclude the @ that precedes a form ID.
fn annotation(parse: &folio_reed::Parse, before: &str) -> bool {
    before.ends_with('@')
        && u32::try_from(before.len())
            .ok()
            .and_then(|at| parse.syntax().token_at_offset(at.into()).left_biased())
            .and_then(|token| token.parent())
            .is_some_and(|p| p.kind() == folio_reed::SyntaxKind::Annotation)
}

/// Narrow only the binding that occupies this edit. Other candidates may
/// have the same spelling in a different namespace.
fn refine_bound_candidate(
    view: &AnalysisView,
    file: FileId,
    replacement: TextRange,
    candidates: &mut [folio_analysis::CompletionCandidate],
) {
    if replacement.start < replacement.end
        && let Some(occurrence) = view.reed_occurrences(file).iter().find(|item| {
            item.span.range == replacement && !item.declaration && item.ty != Type::Error
        })
        && let Some(candidate) = candidates
            .iter_mut()
            .find(|c| c.symbol == occurrence.symbol && c.definition == occurrence.definition)
    {
        candidate.ty = occurrence.ty.clone();
    }
}

fn words(
    result: &mut Vec<CompletionItem>,
    parse: &folio_reed::Parse,
    offset: rowan::TextSize,
    prefix: &str,
    replacement: TextRange,
    skse: bool,
) {
    use folio_reed::SyntaxKind as K;
    if let Some(pattern) = parse.array_pattern_at(usize::from(offset)) {
        let words = crate::reed::help::array_slots(&pattern, result, replacement);
        add_words(
            result,
            words.iter().copied(),
            "Array pattern",
            prefix,
            replacement,
        );
        return;
    }
    if parse.name_argument(replacement.start).is_some()
        || parse.import_owner(replacement.start).is_some()
    {
        return;
    }
    let root = parse.syntax();
    let at = root.token_at_offset(offset);
    let parent = at
        .clone()
        .right_biased()
        .or_else(|| at.left_biased())
        .and_then(|t| t.parent());
    if parent
        .as_ref()
        .is_some_and(|node| matches!(node.kind(), K::PropertyDecl | K::Accessor))
    {
        add_words(result, ["get", "set"], "Reed accessor", prefix, replacement);
    }
    let module = parent.is_some_and(|node| node.ancestors().any(|n| n.kind() == K::ModuleDecl));
    let words = crate::reed::help::keywords(&root, replacement, module, skse);
    let start = result.len();
    add_words(result, words, "Reed keyword", prefix, replacement);
    if module
        && let Some(event) = result[start..]
            .iter_mut()
            .find(|item| item.label == "event")
    {
        event.documentation = Some(crate::reed::help::event_contract().into());
    }
    add_words(
        result,
        ["Bool", "Float", "Int", "String"],
        "Reed type",
        prefix,
        replacement,
    );
}

fn add_words(
    items: &mut Vec<CompletionItem>,
    words: impl IntoIterator<Item = &'static str>,
    kind: &str,
    prefix: &str,
    replacement: TextRange,
) {
    for word in words {
        if word.starts_with(prefix) && !items.iter().any(|item| item.label == word) {
            items.push(CompletionItem {
                label: word.into(),
                detail: kind.into(),
                insert_text: word.into(),
                kind: 14,
                replacement,
                target: None,
                documentation: crate::reed::help::completion(word),
            });
        }
    }
}

/// A reverse traversal belongs only to an array or a range in a loop source.
fn reversed(
    dot: &folio_reed::SyntaxToken,
    receiver: Option<&Type>,
    text: &str,
    replacement: TextRange,
) -> Option<CompletionItem> {
    use folio_reed::SyntaxKind as K;
    let access = dot.parent().filter(|_| dot.kind() == K::Dot)?;
    if !crate::reed::loop_source(&access) {
        return None;
    }
    let range = access.first_child().is_some_and(|node| {
        node.kind() == K::ParenExpr
            && node
                .first_child()
                .is_some_and(|inner| inner.kind() == K::RangeExpr)
    });
    if !range && !matches!(receiver, Some(Type::Array(_))) {
        return None;
    }
    Some(CompletionItem {
        label: "Reversed".into(),
        detail: "Iterate in reverse order".into(),
        insert_text: if text[replacement.end..].trim_start().starts_with('(') {
            "Reversed"
        } else {
            "Reversed()"
        }
        .into(),
        kind: 2,
        replacement,
        target: None,
        documentation: crate::reed::help::completion("Reversed"),
    })
}
