//! Select the implementation by syntax and enclosing declaration. The body is
//! then bound in isolation, so unrelated functions need not be recoverable.
use std::{fmt::Write, sync::Arc};

use folio_papyrus::{Declaration, LocatedDeclaration, SyntaxErrorKind, declarations, parse};
use folio_source::{SourceSpan, TextRange};

use super::{Diagnostic, PATCH_FILE, Result, Severity, Target, error};

pub(super) struct Fragment {
    pub(super) text: Arc<str>,
    origins: Vec<(usize, TextRange)>,
}

impl Fragment {
    fn original(&self, span: SourceSpan) -> Option<SourceSpan> {
        if span.file != PATCH_FILE {
            return None;
        }
        for (start, original) in &self.origins {
            if let Some(offset) = span.range.start.checked_sub(*start)
                && offset <= original.end - original.start
            {
                return Some(SourceSpan {
                    file: span.file,
                    range: TextRange {
                        start: original.start + offset,
                        end: original.start
                            + (span.range.end - start).min(original.end - original.start),
                    },
                });
            }
        }
        None
    }

    pub(super) fn remap(
        &self,
        mut issues: Vec<Diagnostic>,
        project: &crate::ProjectAnalysisView,
    ) -> Vec<Diagnostic> {
        for issue in &mut issues {
            issue.primary = issue.primary.and_then(|span| self.original(span));
            issue.related.retain_mut(|related| {
                if let Some(span) = self.original(related.span) {
                    related.span = span;
                    true
                } else {
                    // The returned ranges are all relative to the patch. Resolve
                    // other project locations while this view is still available.
                    let at = related.span;
                    if let Some(source) = project.sources.get(&at.file) {
                        let position = project
                            .analysis
                            .line_index(at.file)
                            .and_then(|lines| lines.line_col(at.range.start))
                            .map_or_else(String::new, |(line, col)| {
                                format!(":{}:{}", line + 1, col + 1)
                            });
                        write!(
                            issue.message,
                            "\n    {}{position}: {}",
                            source.display_path, related.message,
                        )
                        .expect("String writes are infallible");
                    }
                    false
                }
            });
        }
        issues
    }
}

fn matches_scope(target: &Target<'_>, scope: Option<&LocatedDeclaration>, bare: bool) -> bool {
    match (scope.map(|item| &item.declaration), target.property) {
        (None, _) if bare => true,
        (None, None) => target.state.is_empty(),
        (Some(Declaration::State { name, .. }), None) => name.eq_ignore_ascii_case(target.state),
        (Some(Declaration::Property { name, ty, .. }), Some((property, expected))) => {
            name.eq_ignore_ascii_case(property) && ty.eq_ignore_ascii_case(expected)
        },
        _ => false,
    }
}

pub(super) fn select(target: &Target<'_>, source: &str) -> Result<Fragment> {
    let parsed = parse(source, target.dialect);
    let items = declarations(&parsed);
    let mut imports = Vec::new();
    let mut scope = None;
    let mut selected = None;
    let mut script = false;
    let bare = items
        .iter()
        .filter(|item| !matches!(item.declaration, Declaration::Import { .. }))
        .count()
        == 1;
    for item in &items {
        match &item.declaration {
            Declaration::Script { name, parent, .. } => {
                if script
                    || !name.eq_ignore_ascii_case(target.script)
                    || !parent
                        .as_deref()
                        .unwrap_or_default()
                        .eq_ignore_ascii_case(target.parent)
                {
                    return Err(error(
                        "pex.patch-owner",
                        format!(
                            "expected a single script {} with its original parent",
                            target.script
                        ),
                    ));
                }
                script = true;
            },
            Declaration::Import { .. } => imports.push(item.range),
            Declaration::State { .. } | Declaration::Property { .. } => scope = Some(item),
            Declaration::Function { name, .. } | Declaration::Event { name, .. } => {
                let enclosing = scope.filter(|outer| outer.range.end >= item.range.end);
                if name.eq_ignore_ascii_case(target.name)
                    && matches_scope(target, enclosing, bare)
                    && selected.replace(item.range).is_some()
                {
                    return Err(error(
                        "pex.patch-ambiguous",
                        format!("multiple source bodies match {}", target.name),
                    ));
                }
            },
            Declaration::Variable { .. } => {},
        }
    }
    let Some(body) = selected else {
        return Err(error(
            "pex.patch-source",
            format!(
                "missing matching source implementation for {}",
                target
                    .file
                    .member_name(target.id)
                    .unwrap_or_else(|| target.name.to_owned())
            ),
        ));
    };
    if let Some(issue) = parsed.errors.iter().find(|issue| {
        // Initial discovery accepts headerless fragments. The isolated source
        // below always receives a header and must pass the complete parser.
        let missing_header = !script
            && issue.kind == SyntaxErrorKind::ExpectedDeclaration
            && issue.range.start == issue.range.end;
        !missing_header
            && (bare || (body.start <= issue.range.start && issue.range.start < body.end))
    }) {
        return Err(vec![
            Diagnostic::new("papyrus.syntax", Severity::Error, issue.message.clone()).at(
                SourceSpan {
                    file: PATCH_FILE,
                    range: issue.range,
                },
            ),
        ]);
    }

    Ok(isolate(target, source, imports, body))
}

/// Preserve parser validation, implicit Self, dispatch and explicit imports.
fn isolate(
    target: &Target<'_>,
    source: &str,
    imports: Vec<TextRange>,
    body: TextRange,
) -> Fragment {
    let mut text = format!("ScriptName {}", target.script);
    if !target.parent.is_empty() {
        text.push_str(" Extends ");
        text.push_str(target.parent);
    }
    text.push('\n');
    let mut origins = Vec::new();
    for range in imports {
        origins.push((text.len(), range));
        text.push_str(&source[range.start..range.end]);
        text.push('\n');
    }
    let closing = if let Some((name, ty)) = target.property {
        writeln!(text, "{ty} Property {name}").expect("String writes are infallible");
        "EndProperty\n"
    } else if target.state.is_empty() {
        ""
    } else {
        writeln!(text, "State {}", target.state).expect("String writes are infallible");
        "EndState\n"
    };
    origins.push((text.len(), body));
    text.push_str(&source[body.start..body.end]);
    text.push('\n');
    text.push_str(closing);
    Fragment {
        text: Arc::from(text),
        origins,
    }
}
