//! Completion edits and argument hints derived from shared semantic facts.
use std::cmp::Ordering;

use folio_analysis::{AnalysisView, SourceLanguage};
use folio_hir::{MemberNamespace, Symbol, Type};
use folio_papyrus::{PapyrusDialect, SyntaxKind};
use folio_source::{FileId, TextRange};

use crate::{navigation::name, symbols};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub kind: u32,
    pub target: Option<CompletionTarget>,
    pub replacement: TextRange,
    pub insert_text: String,
    pub documentation: Option<String>,
}

/// Facts retained with the candidate list for lazy documentation resolution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionTarget {
    pub symbol: Symbol,
    definition: Option<folio_source::SourceSpan>,
    language: SourceLanguage,
    ty: Type,
    receiver: Option<Type>,
}

pub fn completion_hover(view: &crate::IdeSnapshot, item: &CompletionItem) -> Option<crate::Hover> {
    let target = item.target.as_ref()?;
    let symbol = &target.symbol;
    tracing::debug!(?symbol, "resolving completion presentation");
    if let Symbol::Intrinsic { name } = symbol {
        return crate::presentation::intrinsic_in(name, target.receiver.as_ref(), target.language);
    }
    let mut result = crate::presentation::hover_at_definition(view, symbol, target.definition)?;
    if target.language == SourceLanguage::Reed {
        crate::reed::at_use(&mut result, view.analysis(), &target.ty);
    }
    Some(result)
}

/// Offers selected semantic names; the checker owns scope and member precedence.
/// # Errors
/// Returns an analysis cancellation error when the supplied predicate cancels the query.
pub fn completion(
    view: &AnalysisView,
    file: FileId,
    byte: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<CompletionItem>, folio_analysis::AnalysisCancelled> {
    checkpoint(cancelled)?;
    let Some(text) = view.text(file) else {
        return Ok(Vec::new());
    };
    if byte > text.len() || !text.is_char_boundary(byte) {
        return Ok(Vec::new());
    }
    if let Some(parse) = view.reed_parse(file) {
        return reed_completion(view, file, byte, text, &parse, cancelled);
    }
    let Some(parse) = view.parse(file) else {
        return Ok(Vec::new());
    };
    let Some(offset) = byte.try_into().ok() else {
        return Ok(Vec::new());
    };
    if let Some(token) = parse.syntax().token_at_offset(offset).right_biased() {
        let range = token.text_range();
        if usize::from(range.start()) <= byte
            && byte < usize::from(range.end())
            && matches!(token.kind(), SyntaxKind::String | SyntaxKind::Comment)
        {
            return Ok(Vec::new());
        }
    }
    let mut cancellation = Cancellation::new(cancelled);
    let replacement = identifier_range(text, byte);
    let TextRange { start, .. } = replacement;
    let prefix = &text[start..byte];
    let before = text[..start].trim_end();
    view.try_warm_semantics(cancelled)?;
    let Some(script) = view.hir(file) else {
        return Ok(Vec::new());
    };
    let mut receiver = None;
    if let Some(before_dot) = before.strip_suffix('.') {
        let dot = before_dot.len();
        let mut selected = None;
        for (_, fact) in script.expressions() {
            cancellation.check()?;
            if fact.span.file == file
                && fact.span.range.end <= dot
                && text[fact.span.range.end..dot].trim().is_empty()
                && selected.is_none_or(|previous: &folio_hir::ExpressionFact| {
                    previous.span.range.end <= fact.span.range.end
                })
            {
                selected = Some(fact);
            }
        }
        if let Some(fact) = selected
            && matches!(fact.ty, Type::Script(_) | Type::Array(_))
        {
            receiver = Some(fact);
        }
        if receiver.is_none() {
            return Ok(Vec::new());
        }
    }
    let candidates = view.completion_candidates(file, byte, receiver, prefix, cancelled)?;
    let receiver = receiver.map(|fact| (&fact.ty, script.language));
    let mut result = present_candidates(
        candidates,
        script.language,
        receiver,
        replacement,
        &mut cancellation,
    )?;
    if receiver.is_none() {
        result = merge_keywords(
            result,
            parse.dialect,
            prefix,
            replacement,
            &mut cancellation,
        )?;
    }
    checkpoint(cancelled)?;
    tracing::debug!(
        ?file,
        byte,
        candidates = result.len(),
        "completion candidates collected"
    );
    Ok(result)
}

/// Keep completion active inside interpolation expressions but not their surrounding text.
fn reed_code_offset(parse: &folio_reed::Parse, byte: usize) -> Option<rowan::TextSize> {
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

/// Use the checker's lexical scopes, including imports local to this particular impl.
fn reed_completion(
    view: &AnalysisView,
    file: FileId,
    byte: usize,
    text: &str,
    parse: &folio_reed::Parse,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<CompletionItem>, folio_analysis::AnalysisCancelled> {
    let Some(offset) = reed_code_offset(parse, byte) else {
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
    let receiver_end = before
        .strip_suffix("?.")
        .or_else(|| before.strip_suffix('.').filter(|s| !s.ends_with('.')))
        .map(|source| source.trim_end().len());
    if reed_annotation(parse, before) {
        let mut items = Vec::new();
        add_reed_words(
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
        script
            .as_ref()?
            .expressions()
            .filter(|(_, fact)| fact.span.file == file && fact.span.range.end == end)
            .min_by_key(|(_, fact)| fact.span.range.start)
            .map(|(_, fact)| fact)
    });
    let mut candidates = view.completion_candidates(file, byte, receiver, prefix, cancelled)?;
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
    if receiver_end.is_none()
        && let Some(pattern) = parse.array_pattern_at(byte)
    {
        let words = crate::reed::help::array_slots(&pattern, &mut result, replacement);
        add_reed_words(
            &mut result,
            words.iter().copied(),
            "Array pattern",
            prefix,
            replacement,
        );
    } else if receiver_end.is_some()
        && "Reversed".starts_with(prefix)
        && let Ok(end) = before.len().try_into()
        && let Some(dot) = parse.syntax().token_at_offset(end).left_biased()
        && can_reverse(&dot, receiver)
    {
        result.push(CompletionItem {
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
        });
    } else if receiver_end.is_none()
        && parse.name_argument(replacement.start).is_none()
        && parse.import_owner(replacement.start).is_none()
    {
        reed_words(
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
fn reed_annotation(parse: &folio_reed::Parse, before: &str) -> bool {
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

fn reed_words(
    result: &mut Vec<CompletionItem>,
    parse: &folio_reed::Parse,
    offset: rowan::TextSize,
    prefix: &str,
    replacement: TextRange,
    skse: bool,
) {
    use folio_reed::SyntaxKind as K;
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
        add_reed_words(result, ["get", "set"], "Reed accessor", prefix, replacement);
    }
    let module = parent.is_some_and(|node| node.ancestors().any(|n| n.kind() == K::ModuleDecl));
    let words = crate::reed::help::keywords(&root, replacement, module, skse);
    let start = result.len();
    add_reed_words(result, words, "Reed keyword", prefix, replacement);
    if module
        && let Some(event) = result[start..]
            .iter_mut()
            .find(|item| item.label == "event")
    {
        event.documentation = Some(crate::reed::help::event_contract().into());
    }
    add_reed_words(
        result,
        ["Bool", "Float", "Int", "String"],
        "Reed type",
        prefix,
        replacement,
    );
}

fn add_reed_words(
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

/// A reverse traversal belongs to the loop source. Other array expressions
/// and receivers inside the loop body have only the ordinary intrinsics.
fn can_reverse(dot: &folio_reed::SyntaxToken, receiver: Option<&Type>) -> bool {
    use folio_reed::SyntaxKind as K;
    let Some(access) = dot.parent().filter(|_| dot.kind() == K::Dot) else {
        return false;
    };
    if !crate::reed::loop_source(&access) {
        return false;
    }
    matches!(receiver, Some(Type::Array(_)))
        || access.first_child().is_some_and(|node| {
            node.kind() == K::ParenExpr
                && node
                    .first_child()
                    .is_some_and(|inner| inner.kind() == K::RangeExpr)
        })
}

/// Replace the whole ASCII identifier around a valid UTF-8 cursor position.
fn identifier_range(text: &str, byte: usize) -> TextRange {
    let mut start = byte;
    while start > 0
        && (text.as_bytes()[start - 1].is_ascii_alphanumeric()
            || text.as_bytes()[start - 1] == b'_')
    {
        start -= 1;
    }
    let mut end = byte;
    while end < text.len()
        && (text.as_bytes()[end].is_ascii_alphanumeric() || text.as_bytes()[end] == b'_')
    {
        end += 1;
    }
    TextRange { start, end }
}

/// The checker selects each candidate and its namespace, including inherited SDK members.
fn present_candidates(
    candidates: Vec<folio_analysis::CompletionCandidate>,
    language: SourceLanguage,
    receiver: Option<(&Type, SourceLanguage)>,
    replacement: TextRange,
    cancellation: &mut Cancellation<'_>,
) -> Result<Vec<CompletionItem>, folio_analysis::AnalysisCancelled> {
    candidates
        .into_iter()
        .map(|candidate| {
            cancellation.check()?;
            let detail = match (&candidate.symbol, &candidate.spelling, &candidate.ty) {
                (Symbol::State { .. }, ..) => "State".into(),
                (Symbol::ModEvent { .. }, ..) => "Mod event".into(),
                (Symbol::Enum { .. }, _, Type::Enum { flags, .. }) => {
                    if *flags { "flags" } else { "enum" }.into()
                },
                (_, Some(_), Type::None) => "none".into(),
                (_, Some(_), Type::Void) => "No return value".into(),
                _ => crate::display_type(&candidate.ty),
            };
            let detail = match &candidate.extension {
                Some(source) => format!("{detail} (extension from {source})"),
                None => detail,
            };
            let label = candidate
                .spelling
                .unwrap_or_else(|| name(&candidate.symbol).to_owned());
            let kind = match &candidate.symbol {
                Symbol::State { .. } => 9,
                Symbol::ModEvent { .. } => 23,
                Symbol::Enum { .. } => 13,
                Symbol::Variant { .. } => 20,
                Symbol::Script(_) | Symbol::SelfReceiver { .. } | Symbol::ParentReceiver { .. } => {
                    7
                },
                Symbol::Form { .. }
                | Symbol::Parameter { .. }
                | Symbol::Local { .. }
                | Symbol::Member {
                    namespace: MemberNamespace::Variable,
                    ..
                } => 6,
                Symbol::Member {
                    namespace: MemberNamespace::Property,
                    ..
                } => 10,
                Symbol::Member {
                    namespace: MemberNamespace::Callable,
                    ..
                }
                | Symbol::StateMember { .. }
                | Symbol::PropertyAccessor { .. } => 3,
                Symbol::Intrinsic { name } => {
                    if folio_analysis::intrinsic_signature(name, receiver)
                        .is_some_and(|signature| signature.callable)
                    {
                        3
                    } else {
                        10
                    }
                },
            };
            Ok(CompletionItem {
                label: label.clone(),
                insert_text: label,
                kind,
                detail,
                documentation: None,
                target: Some(CompletionTarget {
                    receiver: if matches!(candidate.symbol, Symbol::Intrinsic { .. }) {
                        receiver.map(|(ty, _)| ty.clone())
                    } else {
                        None
                    },
                    symbol: candidate.symbol,
                    definition: candidate.definition,
                    language,
                    ty: candidate.ty,
                }),
                replacement,
            })
        })
        .collect::<Result<Vec<_>, folio_analysis::AnalysisCancelled>>()
}

/// Merge ordered keywords with semantic names, preferring semantic entries on collisions.
fn merge_keywords(
    result: Vec<CompletionItem>,
    dialect: PapyrusDialect,
    prefix: &str,
    replacement: TextRange,
    cancellation: &mut Cancellation<'_>,
) -> Result<Vec<CompletionItem>, folio_analysis::AnalysisCancelled> {
    let mut keywords = Vec::new();
    // Length is offered by array completion. The composite state declaration
    // and standard flags are useful completions without being reserved names.
    let words = dialect
        .keywords()
        .iter()
        .copied()
        .filter(|word| *word != "Length")
        .map(|word| (word, "Papyrus keyword"))
        .chain(
            dialect
                .standard_flags()
                .iter()
                .map(|flag| (flag.name, "Papyrus flag")),
        )
        .chain([("Auto State", "Papyrus state declaration")]);
    for (keyword, detail) in words {
        cancellation.check()?;
        if keyword
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        {
            keywords.push(CompletionItem {
                label: keyword.into(),
                detail: detail.into(),
                kind: 14,
                target: None,
                replacement,
                insert_text: keyword.into(),
                documentation: crate::language_help::completion(keyword, dialect),
            });
        }
    }
    keywords.sort_unstable_by(|a, b| compare_labels(&a.label, &b.label));
    // Merge already ordered inputs, retaining the semantic item on keyword collisions.
    let mut candidates = result.into_iter().peekable();
    let mut keywords = keywords.into_iter().peekable();
    let mut result = Vec::with_capacity(candidates.len() + keywords.len());
    while let (Some(candidate), Some(keyword)) = (candidates.peek(), keywords.peek()) {
        cancellation.check()?;
        match compare_labels(&candidate.label, &keyword.label) {
            Ordering::Less => result.push(candidates.next().expect("peeked completion item")),
            Ordering::Greater => result.push(keywords.next().expect("peeked completion item")),
            Ordering::Equal => {
                result.push(candidates.next().expect("peeked completion item"));
                keywords.next();
            },
        }
    }
    result.extend(candidates);
    result.extend(keywords);
    Ok(result)
}

fn compare_labels(left: &str, right: &str) -> Ordering {
    left.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
}

fn checkpoint(cancelled: &dyn Fn() -> bool) -> Result<(), folio_analysis::AnalysisCancelled> {
    if cancelled() {
        Err(folio_analysis::AnalysisCancelled)
    } else {
        Ok(())
    }
}

/// Bound cancellation latency without acquiring the adapter's request lock per item.
struct Cancellation<'a> {
    cancelled: &'a dyn Fn() -> bool,
    remaining: u8,
}

impl<'a> Cancellation<'a> {
    fn new(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            cancelled,
            remaining: 0,
        }
    }

    fn check(&mut self) -> Result<(), folio_analysis::AnalysisCancelled> {
        if self.remaining == 0 {
            checkpoint(self.cancelled)?;
            self.remaining = 63;
        } else {
            self.remaining -= 1;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InlayHint {
    pub byte: usize,
    pub label: String,
    pub kind: InlayKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InlayKind {
    Parameter(Symbol),
    Type,
}

/// Maps source-order arguments back to declaration order and omits explicit or obvious labels.
pub fn parameter_hints(view: &AnalysisView, file: FileId, range: TextRange) -> Vec<InlayHint> {
    let Some(text) = view.text(file) else {
        return Vec::new();
    };
    let case_sensitive = view.language(file) == Some(folio_hir::SourceLanguage::Reed);
    let mut result = Vec::new();
    for script in view.owners_in_file(file) {
        let index = symbols::MemberIndex::new(&script);
        for (body, expression) in script.expressions() {
            if expression.span.file != file
                || script.module_helpers.contains(&body.member)
                || !symbols::source_call(body, expression)
            {
                continue;
            }
            let Some((member, arguments)) = index.call(view, body, expression) else {
                continue;
            };
            let offset = usize::from(symbols::extension_call(body, expression));
            for argument in &arguments[offset..] {
                let span = body[argument.value].span;
                if span.file != file {
                    continue;
                }
                let at = span.range;
                if argument.label.is_some() || !(range.start..=range.end).contains(&at.start) {
                    continue;
                }
                let Some(parameter) = argument
                    .parameter
                    .and_then(|slot| member.parameters.get(slot))
                else {
                    continue;
                };
                let label = symbols::parameter_name(view, &member, parameter);
                let Some(source) = text.get(at.start..at.end).map(str::trim) else {
                    continue;
                };
                if source == label || (!case_sensitive && source.eq_ignore_ascii_case(label)) {
                    continue;
                }
                result.push(InlayHint {
                    byte: at.start,
                    label: format!("{label}:"),
                    kind: InlayKind::Parameter(Symbol::Parameter {
                        owner: Box::new(member.symbol.clone()),
                        name: parameter.name.clone(),
                    }),
                });
            }
        }
    }
    result.sort_by_key(|item| item.byte);
    result.dedup_by(|a, b| a.byte == b.byte && a.label == b.label);
    result
}

#[cfg(test)]
mod tests;
