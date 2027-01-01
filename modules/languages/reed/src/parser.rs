//! The parser records lossless Rowan nodes and builds located syntax in the same pass.
use folio_source::TextRange;
use rowan::{Checkpoint, GreenNodeBuilder};

use crate::{
    LexToken, Name, Parse, SyntaxError, SyntaxErrorKind, SyntaxKind as K, is_keyword, lex,
};

mod declarations;
mod expressions;
mod statements;

/// Shares the resource bound used by Folio's other source frontend.
const MAX_NESTING: usize = 128;

pub fn parse(source: &str) -> Parse {
    let mut parser = Parser {
        source,
        tokens: lex(source),
        cursor: 0,
        end: 0,
        builder: GreenNodeBuilder::new(),
        errors: Vec::new(),
        height: 0,
    };
    parser.builder.start_node(K::Root.raw());
    let fragments = parser.fragments();
    parser.trivia();
    parser.finish();
    let green = parser.builder.finish();
    debug_assert_eq!(green.text_len(), rowan::TextSize::of(source));
    Parse {
        green,
        fragments,
        errors: parser.errors,
    }
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<LexToken>,
    cursor: usize,
    /// End of the last significant token. Never includes skipped trivia.
    end: usize,
    builder: GreenNodeBuilder<'static>,
    errors: Vec<SyntaxError>,
    /// Maximum expression depth for the current group of sibling operands.
    height: usize,
}

impl<'a> Parser<'a> {
    fn significant(&self) -> impl Iterator<Item = LexToken> + '_ {
        self.tokens[self.cursor..]
            .iter()
            .copied()
            .filter(|token| !token.kind.is_trivia())
    }

    fn current(&self) -> Option<LexToken> { self.significant().next() }

    fn text(&self) -> &'a str { self.current().map_or("", |token| token.text(self.source)) }

    fn at(&self, kind: K) -> bool { self.current().is_some_and(|token| token.kind == kind) }

    fn start(&self) -> usize {
        self.current()
            .map_or(self.source.len(), |token| token.range.start)
    }

    fn range(&self, start: usize) -> TextRange {
        TextRange {
            start,
            end: self.end.max(start),
        }
    }

    fn mark(&mut self) -> Checkpoint {
        self.trivia();
        self.builder.checkpoint()
    }

    fn begin(&mut self, kind: K) {
        self.trivia();
        self.builder.start_node(kind.raw());
    }

    fn wrap(&mut self, checkpoint: Checkpoint, kind: K) {
        self.builder.start_node_at(checkpoint, kind.raw());
    }

    fn finish(&mut self) { self.builder.finish_node(); }

    fn emit(&mut self, token: LexToken) {
        let issue = match token.kind {
            K::UnclosedString => Some((SyntaxErrorKind::UnclosedString, "unterminated string")),
            K::UnclosedComment => Some((
                SyntaxErrorKind::UnclosedComment,
                "unterminated block comment",
            )),
            _ => None,
        };
        if let Some((kind, message)) = issue {
            self.report(kind, token.range, message);
            self.builder.start_node(K::Error.raw());
        }
        self.builder
            .token(token.kind.raw(), token.text(self.source));
        if issue.is_some() {
            self.finish();
        }
        self.cursor += 1;
    }

    fn trivia(&mut self) {
        while let Some(&token) = self.tokens.get(self.cursor) {
            if !token.kind.is_trivia() {
                break;
            }
            self.emit(token);
        }
    }

    fn bump(&mut self) {
        self.trivia();
        if let Some(&token) = self.tokens.get(self.cursor) {
            self.emit(token);
            self.end = token.range.end;
        }
    }

    fn eat(&mut self, kind: K) -> bool {
        if !self.at(kind) {
            return false;
        }
        self.bump();
        true
    }

    fn eat_word(&mut self, text: &str) -> bool {
        if self.text() != text {
            return false;
        }
        self.bump();
        true
    }

    fn expect(&mut self, kind: K, message: &str) -> bool {
        if self.eat(kind) {
            return true;
        }
        self.missing(message);
        false
    }

    fn word(&mut self) -> Name {
        let start = self.start();
        let text = self.text().to_owned();
        self.bump();
        Name {
            text,
            range: self.range(start),
        }
    }

    fn name(&mut self, message: &str) -> Name {
        if self.at(K::Ident) && !is_keyword(self.text()) {
            return self.word();
        }
        let range = self.missing(message);
        Name {
            text: String::new(),
            range,
        }
    }

    fn report(&mut self, kind: SyntaxErrorKind, range: TextRange, message: &str) {
        self.errors.push(SyntaxError {
            kind,
            message: message.into(),
            range,
        });
    }

    /// An absent token has an empty source range, leaving a synchronizing
    /// delimiter available to the enclosing production.
    fn missing(&mut self, message: &str) -> TextRange {
        let start = self.start();
        let range = TextRange { start, end: start };
        self.report(SyntaxErrorKind::Missing, range, message);
        self.begin(K::Missing);
        self.finish();
        range
    }

    fn unexpected(&mut self, message: &str) {
        if let Some(token) = self.current() {
            self.report(SyntaxErrorKind::Unexpected, token.range, message);
            self.begin(K::Error);
            self.bump();
            self.finish();
        } else {
            self.missing(message);
        }
    }

    /// Synchronize iteratively. Do not recurse into the input that exceeded
    /// the budget, or consume the enclosing scope's closing punctuation.
    fn nesting_error(&mut self) {
        let start = self.start();
        self.begin(K::Error);
        let mut open = 0usize;
        while let Some(token) = self.current() {
            match token.kind {
                K::RBrace
                | K::RParen
                | K::RBracket
                | K::InterpolationClose
                | K::Comma
                | K::Semicolon
                    if open == 0 =>
                {
                    break;
                },
                K::LBrace | K::LParen | K::LBracket | K::SafeBracket | K::InterpolationOpen => {
                    open += 1;
                },
                K::RBrace | K::RParen | K::RBracket | K::InterpolationClose => open -= 1,
                _ => {},
            }
            self.bump();
        }
        self.finish();
        self.report(
            SyntaxErrorKind::NestingLimit,
            self.range(start),
            "syntax nesting limit exceeded",
        );
    }
}
