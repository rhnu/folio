//! Event implementations use the selected contract and never edit another script.
use folio_analysis::{AnalysisCancelled, AnalysisView, ReedEvent};
use folio_reed::{Parse, SyntaxKind as K};
use folio_source::{FileId, TextRange};

use crate::{CompletionItem, IdeSnapshot, display_type};

#[cfg(test)]
mod tests;

fn signature(event: &ReedEvent) -> String {
    let parameters = event
        .parameters
        .iter()
        .map(|(name, ty)| format!("{name}: {}", display_type(ty)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("event {}({parameters})", event.name)
}

enum StatePosition {
    Header { keyword: bool },
    Parameter { event: String, slot: usize },
}

/// Do not offer event headers or parameter slots inside a method body.
fn state_position(parse: &Parse, start: usize) -> Option<(String, StatePosition)> {
    let mut token = parse
        .syntax()
        .token_at_offset(start.try_into().ok()?)
        .left_biased()?;
    while token.kind().is_trivia() {
        token = token.prev_token()?;
    }
    let parent = token.parent()?;
    let state = parent.ancestors().find(|n| n.kind() == K::StateDecl)?;
    let position = match token.kind() {
        K::LParen | K::Comma if parent.kind() == K::ParameterList => {
            let declaration = parent.parent().filter(|n| n.kind() == K::EventDecl)?;
            let event = declaration
                .children_with_tokens()
                .filter_map(folio_reed::SyntaxElement::into_token)
                .find(|t| t.kind() == K::Ident && t.text() != "event")?;
            let slot = parent
                .children_with_tokens()
                .filter(|t| {
                    t.kind() == K::Comma && t.text_range().end() <= token.text_range().end()
                })
                .count();
            StatePosition::Parameter {
                event: event.text().into(),
                slot,
            }
        },
        K::LBrace if parent == state => StatePosition::Header { keyword: false },
        K::Ident if token.text() == "event" && parent.kind() == K::EventDecl => {
            StatePosition::Header { keyword: true }
        },
        K::RBrace | K::Semicolon
            if parent.ancestors().any(|n| {
                matches!(n.kind(), K::EventDecl | K::FunctionDecl)
                    && n.parent().as_ref() == Some(&state)
                    && n.text_range().end() == token.text_range().end()
            }) =>
        {
            StatePosition::Header { keyword: false }
        },
        _ => return None,
    };
    let name = state
        .children_with_tokens()
        .filter_map(folio_reed::SyntaxElement::into_token)
        .find(|t| t.kind() == K::Ident && !matches!(t.text(), "auto" | "state"))?;
    Some((name.text().into(), position))
}

pub(super) fn state_completion(
    view: &AnalysisView,
    file: FileId,
    parse: &Parse,
    replacement: TextRange,
    prefix: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Vec<CompletionItem>>, AnalysisCancelled> {
    let Some((state, position)) = state_position(parse, replacement.start) else {
        return Ok(None);
    };
    let keyword = match position {
        StatePosition::Header { keyword } => keyword,
        StatePosition::Parameter { event, slot } => {
            let Some((name, ty)) =
                view.reed_state_parameter(file, replacement.start, &state, &event, slot)
            else {
                return Ok(Some(Vec::new()));
            };
            let items = [name.as_str(), "_"]
                .into_iter()
                .filter(|label| label.starts_with(prefix) && folio_reed::is_identifier(label))
                .map(|label| CompletionItem {
                    label: label.into(),
                    detail: format!("{name}: {}", display_type(&ty)),
                    insert_text: label.into(),
                    kind: 6,
                    replacement,
                    target: None,
                    documentation: None,
                })
                .collect();
            return Ok(Some(items));
        },
    };
    let events = view.reed_state_events(file, replacement.start, &state, prefix, cancelled)?;
    let has_parameters = view
        .text(file)
        .is_some_and(|source| source[replacement.end..].trim_start().starts_with('('));
    let mut options = Vec::new();
    for event in events {
        let names = event
            .parameters
            .iter()
            .map(|(name, _)| {
                if folio_reed::is_identifier(name) {
                    name.as_str()
                } else {
                    "_"
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let lead = if keyword { "" } else { "event " };
        let insert_text = if has_parameters {
            format!("{lead}{}", event.name)
        } else {
            format!("{lead}{}({names});", event.name)
        };
        options.push(CompletionItem {
            detail: signature(&event),
            label: event.name,
            insert_text,
            kind: 23,
            replacement,
            target: None,
            documentation: None,
        });
    }
    if !keyword {
        for word in ["event", "fn"]
            .into_iter()
            .filter(|word| word.starts_with(prefix))
        {
            options.push(CompletionItem {
                label: word.into(),
                detail: "Reed keyword".into(),
                insert_text: word.into(),
                kind: 14,
                replacement,
                target: None,
                documentation: crate::reed::help::completion(word),
            });
        }
    }
    Ok(Some(options))
}

/// A single insertion into the current file, computed from a diagnostic in this revision.
#[derive(Debug, PartialEq, Eq)]
pub struct CallbackAction {
    pub title: String,
    pub offset: usize,
    pub text: String,
}

pub fn reed_callback_actions(
    view: &IdeSnapshot,
    file: FileId,
    range: TextRange,
) -> Vec<CallbackAction> {
    let analysis = view.analysis();
    let Some(parse) = analysis.reed_parse(file) else {
        return Vec::new();
    };
    if !analysis.reed_skse() || analysis.reed_module(file).is_some() || !parse.errors.is_empty() {
        return Vec::new();
    }
    let Some(text) = analysis.text(file) else {
        return Vec::new();
    };
    analysis
        .diagnostics(file)
        .into_iter()
        .flatten()
        .filter(|error| error.code == "reed.unknown-function")
        .filter_map(|error| {
            let at = error.primary?;
            if at.file != file || at.range.start > range.end || at.range.end < range.start {
                return None;
            }
            let event = analysis.missing_reed_callback(at)?;
            let fragment = parse
                .fragments
                .iter()
                .find(|f| f.range.start <= at.range.start && at.range.end <= f.range.end)?;
            let declaration = format!("export {};", signature(&event));
            let (offset, text) = insertion(text, fragment, &declaration)?;
            Some(CallbackAction {
                title: format!("Create export event {}", event.name),
                offset,
                text,
            })
        })
        .collect()
}

fn insertion(
    text: &str,
    fragment: &folio_reed::Fragment,
    declaration: &str,
) -> Option<(usize, String)> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if fragment.file_scoped {
        let before = if text.ends_with('\n') { "" } else { newline };
        return Some((
            text.len(),
            format!("{before}{newline}{declaration}{newline}"),
        ));
    }
    let before = text.get(..fragment.range.end)?.strip_suffix('}')?;
    let line = before.rsplit_once('\n').map_or(before, |(_, tail)| tail);
    let indent = &line[..line.len() - line.trim_start().len()];
    let start = before.len() - line.len();
    let (offset, prefix, suffix) = if line.trim().is_empty() {
        (start, "", "")
    } else {
        (before.len(), newline, indent)
    };
    Some((
        offset,
        format!("{prefix}{indent}    {declaration}{newline}{suffix}"),
    ))
}
