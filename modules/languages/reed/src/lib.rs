//! Syntax of the experimental Reed language.
use std::sync::Arc;

mod ast;
mod lexer;
mod parser;
mod syntax;

pub use ast::*;
pub use lexer::{KEYWORDS, LexToken, is_identifier, is_keyword, is_modifier, lex};
pub use parser::parse;
pub use syntax::{
    NameOperator, Parse, ReedLanguage, SyntaxElement, SyntaxError, SyntaxErrorKind, SyntaxKind,
    SyntaxNode, SyntaxToken,
};

/// A provider scan and a semantic query can share this exact source revision.
/// The text and tree cannot be replaced independently.
#[derive(Clone, Debug)]
pub struct ParsedSource {
    text: Arc<str>,
    tree: Arc<Parse>,
}

impl ParsedSource {
    #[must_use]
    pub fn new(text: Arc<str>) -> Self {
        Self {
            tree: Arc::new(parse(&text)),
            text,
        }
    }

    #[must_use]
    pub fn text(&self) -> &Arc<str> { &self.text }

    #[must_use]
    pub fn tree(&self) -> &Arc<Parse> { &self.tree }
}

#[cfg(test)]
mod tests;
