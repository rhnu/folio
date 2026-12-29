//! Optional style diagnostics over owned, typed Papyrus facts.

use std::collections::BTreeMap;

use folio_diagnostics::{Diagnostic, Severity};
use folio_hir::{
    BinaryOperator, Body, ExprId, ExpressionFact, ExpressionKind, Script, Statement, Type,
    UnaryOperator,
};

/// Stable rule identity shared by CLI and editor diagnostics.
pub const PREFER_TRUTHY_NONE_CHECK: &str = "papyrus.prefer-truthy-none-check";

/// Effective per-project lint severity. `None` disables a rule.
#[derive(Clone, Debug)]
pub struct LintConfig {
    prefer_truthy_none_check: Option<Severity>,
}

impl Default for LintConfig {
    fn default() -> Self {
        Self {
            prefer_truthy_none_check: Some(Severity::Warning),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    UnknownRule(String),
    InvalidLevel { rule: String, level: String },
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownRule(rule) => write!(formatter, "unknown lint rule {rule}"),
            Self::InvalidLevel { rule, level } => {
                write!(formatter, "invalid lint level {level} for {rule}")
            },
        }
    }
}

impl std::error::Error for ConfigError {}

impl LintConfig {
    /// Validates the rule names and levels supplied by the project manifest.
    ///
    /// # Errors
    /// Returns an error for an unknown rule or an unsupported severity level.
    pub fn from_rules(rules: &BTreeMap<String, String>) -> Result<Self, ConfigError> {
        let mut config = Self::default();
        for (rule, level) in rules {
            if rule != PREFER_TRUTHY_NONE_CHECK {
                return Err(ConfigError::UnknownRule(rule.clone()));
            }
            config.prefer_truthy_none_check = match level.as_str() {
                "off" => None,
                "info" => Some(Severity::Info),
                "warning" => Some(Severity::Warning),
                "error" => Some(Severity::Error),
                _ => {
                    return Err(ConfigError::InvalidLevel {
                        rule: rule.clone(),
                        level: level.clone(),
                    });
                },
            };
        }
        Ok(config)
    }
}

/// Applies the enabled rules without needing successful code generation.
#[tracing::instrument(skip(script, config), fields(bodies = script.bodies.len()))]
pub fn lint_script(script: &Script, config: &LintConfig) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    // Implicit truthiness belongs to Papyrus; the dialect requires a Bool.
    if script.language == folio_hir::SourceLanguage::Folio {
        return diagnostics;
    }
    for body in &script.bodies {
        for expr in body.nodes.expressions() {
            if let ExpressionKind::If {
                condition, else_if, ..
            } = &expr.kind
            {
                visit_condition(body, *condition, config, &mut diagnostics);
                for (condition, _) in else_if {
                    visit_condition(body, *condition, config, &mut diagnostics);
                }
            }
        }
        for statement in body.nodes.statements() {
            if let Statement::While { condition, .. } = statement {
                visit_condition(body, *condition, config, &mut diagnostics);
            }
        }
    }
    diagnostics.sort_by_key(|diagnostic| {
        diagnostic
            .primary
            .map(|span| (span.file, span.range.start, span.range.end))
    });
    tracing::debug!(diagnostics = diagnostics.len(), "lint rules evaluated");
    diagnostics
}

fn visit_condition(body: &Body, id: ExprId, config: &LintConfig, output: &mut Vec<Diagnostic>) {
    let expression = &body[id];
    if expression.ty == Type::Error {
        return;
    }
    match &expression.kind {
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => {
            if operator.kind == BinaryOperator::NotEqual
                && ((none_literal(&body[*left]) && matches!(body[*right].ty, Type::Script(_)))
                    || (none_literal(&body[*right]) && matches!(body[*left].ty, Type::Script(_))))
                && let Some(severity) = config.prefer_truthy_none_check
            {
                output.push(
                    Diagnostic::new(
                        PREFER_TRUTHY_NONE_CHECK,
                        severity,
                        "prefer the script reference directly as the condition",
                    )
                    .at(expression.span),
                );
            }
            // Only logical operands accept an implicit conversion to Bool.
            // A surrounding comparison may require the exact comparison result.
            if matches!(operator.kind, BinaryOperator::And | BinaryOperator::Or) {
                visit_condition(body, *left, config, output);
                visit_condition(body, *right, config, output);
            }
        },
        ExpressionKind::Unary {
            operator: UnaryOperator::Not,
            operand,
        }
        | ExpressionKind::Parenthesized(operand) => {
            visit_condition(body, *operand, config, output);
        },
        _ => {},
    }
}

fn none_literal(expression: &ExpressionFact) -> bool {
    expression.ty == Type::None
        && matches!(&expression.kind, ExpressionKind::Literal(value) if matches!(value.value(), Some(folio_hir::ConstantValue::None)))
}

#[cfg(test)]
mod tests;
