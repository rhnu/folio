//! Syntax of the experimental Folio language.
mod ast;
mod lexer;
mod parser;
mod syntax;

pub use ast::*;
pub use lexer::{KEYWORDS, LexToken, is_identifier, is_keyword, lex};
pub use parser::parse;
pub use syntax::{
    DialectLanguage, Parse, SyntaxElement, SyntaxError, SyntaxErrorKind, SyntaxKind, SyntaxNode,
    SyntaxToken,
};

#[cfg(test)]
mod tests;
