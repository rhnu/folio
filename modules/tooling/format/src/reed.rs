//! Reed has no newline-sensitive grammar. Rebuild only the gaps between
//! original tokens, using CST roles for declarations, blocks and operators.
use folio_reed::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, parse};

use super::{FormatError, INDENT};

/// Format a complete Reed source. Comments and literal spellings are opaque.
///
/// # Errors
/// Refuses recovered trees or any rewrite that changes non-whitespace tokens.
#[tracing::instrument(skip(source), fields(bytes = source.len()))]
pub fn format_reed(source: &str) -> Result<String, FormatError> {
    let parsed = parse(source);
    if !parsed.errors.is_empty() {
        tracing::debug!(
            errors = parsed.errors.len(),
            "Reed formatting rejected invalid syntax"
        );
        return Err(FormatError::ReedSyntax(parsed.errors));
    }
    let root = parsed.syntax();
    let tokens = tokens(&root);
    let mut writer = Writer {
        text: String::with_capacity(source.len()),
        newline: newline(&root, source),
        blocks: Vec::new(),
        parentheses: 0,
        indent: 0,
    };
    let mut previous: Option<&SyntaxToken> = None;
    for current in &tokens {
        if let Some(previous) = previous {
            let start = usize::from(previous.text_range().end());
            let end = usize::from(current.text_range().start());
            writer.separator(previous, current, &source[start..end]);
        }
        writer.token(current, source);
        previous = Some(current);
    }
    if !writer.text.is_empty() {
        writer.text.push_str(writer.newline);
    }
    let changed = writer.text != source;
    if changed {
        let checked = parse(&writer.text);
        if !checked.errors.is_empty() || !equivalent(&tokens, &checked.syntax()) {
            tracing::warn!("Reed formatting changed syntax tokens");
            return Err(FormatError::ChangedTokens);
        }
    }
    tracing::debug!(changed, "Reed source formatted");
    Ok(writer.text)
}

fn tokens(root: &SyntaxNode) -> Vec<SyntaxToken> {
    root.descendants_with_tokens()
        .filter_map(SyntaxElement::into_token)
        .filter(|token| token.kind() != K::Whitespace)
        .collect()
}

fn equivalent(before: &[SyntaxToken], after: &SyntaxNode) -> bool {
    fn identity(token: &SyntaxToken) -> (K, &str) { (token.kind(), token.text()) }
    let after = tokens(after);
    before.iter().map(identity).eq(after.iter().map(identity))
}

/// A multiline comment may have its own line endings. Prefer a separator
/// outside tokens so that moving the comment does not alter the next pass.
fn newline(root: &SyntaxNode, source: &str) -> &'static str {
    fn first(text: &str) -> Option<&'static str> {
        let tail = &text[text.find(['\r', '\n'])?..];
        Some(if tail.starts_with("\r\n") {
            "\r\n"
        } else if tail.starts_with('\r') {
            "\r"
        } else {
            "\n"
        })
    }
    root.descendants_with_tokens()
        .filter_map(SyntaxElement::into_token)
        .filter(|token| token.kind() == K::Whitespace)
        .find_map(|token| first(token.text()))
        .or_else(|| first(source))
        .unwrap_or("\n")
}

struct Writer {
    text: String,
    newline: &'static str,
    /// Expanded blocks remember the indentation of their opening line, which
    /// can itself be a continuation such as a match after an expression arrow.
    blocks: Vec<Option<usize>>,
    parentheses: usize,
    indent: usize,
}

impl Writer {
    fn token(&mut self, token: &SyntaxToken, source: &str) {
        match token.kind() {
            K::LBrace => self
                .blocks
                .push((!compact_block(token, source)).then_some(self.indent)),
            K::RBrace => {
                self.blocks.pop();
            },
            K::LParen | K::LBracket | K::SafeBracket => self.parentheses += 1,
            K::RParen | K::RBracket => self.parentheses -= 1,
            _ => {},
        }
        self.text.push_str(token.text());
    }

    fn separator(&mut self, left: &SyntaxToken, right: &SyntaxToken, gap: &str) {
        let multiline = gap.contains(['\n', '\r']);
        let opening = self.blocks.last().copied().flatten();
        let expanded = opening.is_some();
        let closing = right.kind() == K::RBrace;
        let empty = closing && left.kind() == K::LBrace;
        let boundary = start_of_item(right);
        let comment = left.kind() == K::Comment || right.kind() == K::Comment;
        let annotation = left.kind() == K::Ident && parent(left) == Some(K::Annotation);
        let hard_break = if empty {
            false
        } else if closing || left.kind() == K::LBrace {
            expanded
        } else if right.kind() == K::Comment {
            multiline
        } else {
            boundary.is_some()
                || annotation
                || (comment && multiline)
                || (multiline
                    && right.text() == "else"
                    && matches!(parent(right), Some(K::LocalStmt | K::GuardStmt)))
                || (expanded && left.kind() == K::Comma && parent(left) == Some(K::ImportGroup))
        };
        let continuation = multiline
            && !hard_break
            && !empty
            && (matches!(
                left.kind(),
                K::Arrow | K::LParen | K::Comma | K::LBracket | K::SafeBracket
            ) || (right.text() == "if" && parent(right) == Some(K::MatchGuard))
                || matches!(right.kind(), K::RParen | K::RBracket));
        if hard_break || continuation {
            let depth = opening.map_or(0, |indent| indent + usize::from(!closing));
            let hanging = if matches!(right.kind(), K::RParen | K::RBracket) {
                self.parentheses - 1
            } else if continuation {
                self.parentheses.max(1)
            } else if comment {
                self.parentheses
            } else {
                0
            };
            self.text.push_str(self.newline);
            if !closing
                && left.kind() != K::LBrace
                && (blank_line(gap) || separate_groups(left, boundary))
            {
                self.text.push_str(self.newline);
            }
            self.indent = depth + hanging;
            for _ in 0..self.indent {
                self.text.push_str(INDENT);
            }
        } else if !empty && space(left, right) {
            self.text.push(' ');
        }
    }
}

fn parent(token: &SyntaxToken) -> Option<K> { token.parent().map(|node| node.kind()) }

/// Empty braces stay adjacent. A short expression, guard or method that was
/// already written on one line can stay inline if it contains no nested blocks.
fn compact_block(open: &SyntaxToken, source: &str) -> bool {
    let Some(block) = open
        .parent()
        .filter(|node| matches!(node.kind(), K::Block | K::ImportGroup))
    else {
        return false;
    };
    let range = block.text_range();
    let text = &source[usize::from(range.start())..usize::from(range.end())];
    if text.contains(['\r', '\n']) {
        return false;
    }
    if block.kind() == K::ImportGroup {
        return true;
    }
    block.children().nth(1).is_none()
        && !block
            .descendants()
            .skip(1)
            .any(|node| matches!(node.kind(), K::Block | K::MatchExpr))
        && (block.children().next().is_none()
            || !block.children_with_tokens().any(|t| t.kind() == K::Comment))
}

/// The parser consumes leading trivia before opening an item. A tail expression
/// following a control statement is therefore a boundary even without a semicolon.
fn start_of_item(token: &SyntaxToken) -> Option<K> {
    let at = token.text_range().start();
    token
        .parent()?
        .ancestors()
        .take_while(|node| node.text_range().start() == at)
        // Direct arms and guard exits share a line with their introducer.
        .filter(|node| node.parent().is_none_or(|owner| !matches!(owner.kind(), K::MatchArm | K::LocalStmt | K::GuardStmt)))
        .map(|node| node.kind())
        .find(|kind| {
            matches!(
                kind,
                K::ScriptDecl
                    | K::ImplDecl
                    | K::ModuleDecl
                    | K::ImportDecl
                    | K::FunctionDecl
                    | K::EventDecl
                    | K::PropertyDecl
                    | K::BindingDecl
                    | K::EnumDecl
                    | K::Variant
                    | K::FormDecl
                    | K::MatchArm
                    | K::StateDecl
                    | K::Accessor
                    | K::LocalStmt
                    | K::GuardStmt
                    | K::AssignStmt
                    | K::ReturnStmt
                    | K::DeferStmt
                    | K::WhileStmt
                    | K::ForStmt
                    | K::BreakStmt
                    | K::ContinueStmt
                    | K::ExprStmt
                    | K::TailExpr
            )
        })
}

fn blank_line(gap: &str) -> bool {
    let Some(index) = gap.find(['\r', '\n']) else {
        return false;
    };
    let width = if gap[index..].starts_with("\r\n") {
        2
    } else {
        1
    };
    gap[index + width..].contains(['\r', '\n'])
}

fn separate_groups(left: &SyntaxToken, next: Option<K>) -> bool {
    if left.kind() == K::Comment || next.is_none() {
        return false;
    }
    if matches!(next, Some(K::ScriptDecl | K::ImplDecl | K::ModuleDecl)) {
        return true;
    }
    left.kind() == K::Semicolon
        && match parent(left) {
            Some(K::ScriptDecl | K::ImplDecl | K::ModuleDecl) => true,
            Some(K::ImportDecl) => next != Some(K::ImportDecl),
            _ => false,
        }
}

fn space(left: &SyntaxToken, right: &SyntaxToken) -> bool {
    let (a, b) = (left.kind(), right.kind());
    if (a == K::LBrace && parent(left) == Some(K::ImportGroup))
        || (b == K::RBrace && parent(right) == Some(K::ImportGroup))
    {
        return false;
    }
    if b == K::Colon {
        return parent(right) == Some(K::ScriptDecl);
    }
    if a == K::Question
        && matches!(
            b,
            K::Dot | K::SafeDot | K::DotDot | K::DotDotEq | K::LBracket | K::SafeBracket
        )
    {
        // A nullable cast followed by a postfix operator must keep its own '?'.
        return true;
    }
    if a == K::InterpolationOpen || b == K::InterpolationClose {
        // Adjacent opening braces in literal text are an escape.
        return b == K::LBrace || a == K::RBrace;
    }
    if b == K::DotDot && parent(right) == Some(K::ArrayPattern) {
        return a != K::LBracket;
    }
    if b == K::Dot && parent(right) == Some(K::Argument) {
        return a != K::LParen;
    }
    if matches!(
        a,
        K::InterpolationStart | K::StringChunk | K::InterpolationClose | K::DotDot | K::DotDotEq
    ) || matches!(b, K::InterpolationEnd | K::DotDot | K::DotDotEq)
    {
        return false;
    }
    if matches!(
        b,
        K::Comma
            | K::RParen
            | K::RBracket
            | K::Dot
            | K::SafeDot
            | K::SafeBracket
            | K::Semicolon
            | K::Question
    ) {
        return false;
    }
    if matches!(
        a,
        K::LParen | K::LBracket | K::SafeBracket | K::Dot | K::SafeDot
    ) || (a == K::At && parent(left) == Some(K::Annotation))
        || (matches!(a, K::Plus | K::Minus | K::Bang) && parent(left) == Some(K::UnaryExpr))
    {
        return false;
    }
    if b == K::LParen {
        return matches!(parent(right), Some(K::ParenExpr | K::ForStmt));
    }
    b != K::LBracket || matches!(parent(right), Some(K::ArrayExpr | K::ArrayPattern))
}

#[cfg(test)]
mod tests;
