//! Describe operators and punctuation according to the surrounding Reed syntax.
use folio_reed::SyntaxKind as K;

use super::catalog::{Entry, conditional_binding, entry, event_contract, pattern, word};

pub(super) fn safe_index() -> Entry {
    entry(
        "?[]",
        "Reads an array slot safely. A missing array skips the index. Missing arrays, invalid indices and empty slots yield none. A scalar read requires an immediate ?? default.",
        "let score = scores?[i] ?? 0;",
    )
}

pub(super) fn operator(kind: K, parent: K) -> Option<Entry> {
    Some(match kind {
        K::Question => entry(
            "?",
            "Allows a script or array reference to hold none. For an array this suffix describes the array reference itself.",
            "let owner: Actor? = none;",
        ),
        K::SafeDot => entry(
            "?.",
            "Evaluates the receiver once. If absent, skips the access and any arguments. Follow a scalar result with ?? and a default.",
            "let count = items?.Length ?? 0;",
        ),
        K::CoalesceEq => entry(
            "??=",
            "Reads nullable storage once. Only evaluates and assigns the fallback when the stored value is none.",
            "cachedPlayer ??= Game.GetPlayer();",
        ),
        K::NotIn => entry(
            "!in",
            "Negates membership in an array, FormList, flags mask or Int range. A value below the lower bound skips the upper bound.",
            "if index !in 0..items.Length { return; }",
        ),
        K::Coalesce => entry(
            "??",
            "Uses the left value when present. Only evaluates the fallback if the reference is absent.",
            "let actor = target ?? player;",
        ),
        K::At if parent == K::FormDecl => entry(
            "@",
            "Separates the .esp, .esm or .esl filename from a local FormID between 1 and 0xFFFFFF. Omit the load-order prefix.",
            r#"form Shield: Spell = "Magic.esp" @ 0x801;"#,
        ),
        K::Arrow if parent == K::MatchArm => entry(
            "=>",
            "Separates the patterns from the expression, block or statement to run when an arm matches.",
            "match choice { add => count += 1, _ => return, }",
        ),
        K::Pipe if parent == K::MatchPattern => entry(
            "|",
            "Tests alternatives in order until one matches. Each must bind the same names with matching types. A guard applies to the whole arm.",
            "match pair { [(player), other] | [other, (player)] => other, _ => none }",
        ),
        K::Pipe => entry(
            "|",
            "Combines bits of the same flags type. Runtime operands require skse = true in [languages.reed] and Math.LogicalOr.",
            "let both = Access.Read | Access.Write;",
        ),
        K::Amp => entry(
            "&",
            "Keeps bits set in both masks of the same flags type. Runtime operands require skse = true in [languages.reed] and Math.LogicalAnd.",
            "let shared = permissions & allowed;",
        ),
        K::Arrow => entry(
            "=>",
            "Introduces an expression body whose value becomes the result.",
            "fn Next(i: Int): Int => i + 1;",
        ),
        K::DotDot if parent == K::ArrayPattern => pattern(),
        K::DotDot => entry(
            "..",
            "Forms a half-open Int range for iteration or membership. Includes the lower bound and excludes the upper bound.",
            "for i in 0..items.Length { Visit(i); }",
        ),
        K::DotDotEq => entry(
            "..=",
            "Forms a closed Int range for iteration or membership. Includes both bounds.",
            "if level in 1..=10 { Reward(); }",
        ),
        K::LBracket | K::RBracket => match parent {
            K::ArrayPattern => pattern(),
            K::ArrayExpr => entry(
                "Array literal",
                "Creates a new array of 1 to 128 elements. Expressions run from left to right. An expected type can determine the element type.",
                "let pair: Actor[] = [player, target];",
            ),
            K::TypeRef => entry(
                "[]",
                "A one-dimensional array type. Object slots can hold none even when the array itself is present.",
                "let slots: Actor[] = [none, none];",
            ),
            K::NewArrayExpr => word("new")?,
            _ => entry(
                "[]",
                "Reads or writes the zero-based slot at an Int index. Object slots can hold none.",
                "let first = items[0];",
            ),
        },
        _ => {
            return comparison(kind)
                .or_else(|| arithmetic(kind, parent))
                .or_else(|| punctuation(kind, parent));
        },
    })
}

fn comparison(kind: K) -> Option<Entry> {
    Some(match kind {
        K::Bang => entry("!", "Negates a Bool value.", "if !ready { return; }"),
        K::AndAnd => entry(
            "&&",
            "Logical AND. Skips the right operand when the left operand is false.",
            "if actor != none && actor.IsDead() { return; }",
        ),
        K::OrOr => entry(
            "||",
            "Logical OR. Skips the right operand when the left operand is true.",
            "if actor == none || actor.IsDead() { return; }",
        ),
        K::EqEq => entry(
            "==",
            "Checks whether two compatible values are equal.",
            "if actor == none { return; }",
        ),
        K::NotEq => entry(
            "!=",
            "Checks whether two compatible values differ. Checking a local against none can establish that it is present.",
            "if actor != none { actor.Enable(); }",
        ),
        K::Less => entry(
            "<",
            "Checks whether the left number is less than the right.",
            "if i < count { Visit(i); }",
        ),
        K::LessEq => entry(
            "<=",
            "Checks whether the left number is less than or equal to the right.",
            "if count <= 0 { return; }",
        ),
        K::Greater => entry(
            ">",
            "Checks whether the left number is greater than the right.",
            "if count > 0 { Start(); }",
        ),
        K::GreaterEq => entry(
            ">=",
            "Checks whether the left number is greater than or equal to the right.",
            "if count >= limit { return; }",
        ),
        _ => return None,
    })
}

fn arithmetic(kind: K, parent: K) -> Option<Entry> {
    Some(match kind {
        K::Equals if parent == K::EventDecl => event_contract(),
        K::Equals if parent == K::Argument => entry(
            "=",
            "Supplies an argument by its parameter name. Arguments run in written order.",
            "SetAmount(amount = 2);",
        ),
        K::Equals if parent == K::LetCondition => conditional_binding(),
        K::Equals => entry(
            "=",
            "Initializes a declaration or assigns a value to writable storage.",
            "var count = 0;\ncount = 2;",
        ),
        K::PlusEq => entry(
            "+=",
            "Adds a number or appends a String and assigns the result back.",
            "count += 1;",
        ),
        K::MinusEq => entry(
            "-=",
            "Subtracts a number and assigns the result back.",
            "count -= 1;",
        ),
        K::StarEq => entry(
            "*=",
            "Multiplies by a number and assigns the result back.",
            "cost *= 2;",
        ),
        K::SlashEq => entry(
            "/=",
            "Divides by a number and assigns the result back. Two Int operands use integer division.",
            "cost /= 2;",
        ),
        K::PercentEq => entry(
            "%=",
            "Assigns the integer remainder back to the same location.",
            "index %= size;",
        ),
        K::PipeEq => entry(
            "|=",
            "Adds the selected bits to a writable mask. Requires skse = true in [languages.reed] and Math.LogicalOr.",
            "permissions |= Access.Write;",
        ),
        K::AmpEq => entry(
            "&=",
            "Retains only the selected bits in a writable mask. Requires skse = true in [languages.reed] and Math.LogicalAnd.",
            "permissions &= Access.Read;",
        ),
        K::Plus if parent == K::UnaryExpr => entry(
            "+",
            "Preserves the value of a number.",
            "let amount = +count;",
        ),
        K::Minus if parent == K::UnaryExpr => {
            entry("-", "Negates a number.", "let change = -amount;")
        },
        K::Plus => entry(
            "+",
            "Adds numbers or joins two strings. Convert other values explicitly or use interpolation.",
            r#"let message = "Hello " + name;"#,
        ),
        K::Minus => entry(
            "-",
            "Subtracts the right number from the left.",
            "let remaining = total - used;",
        ),
        K::Star => entry("*", "Multiplies two numbers.", "let cost = price * count;"),
        K::Slash => entry(
            "/",
            "Divides numbers. Two Int operands use integer division.",
            "let average = (sum as Float) / count;",
        ),
        K::Percent => entry(
            "%",
            "Returns the remainder after integer division.",
            "let slot = index % size;",
        ),
        _ => return None,
    })
}

fn punctuation(kind: K, parent: K) -> Option<Entry> {
    Some(match kind {
        K::Dot if parent == K::Argument => entry(
            ".name",
            "Passes a value to the parameter of the same name. Equivalent to name = name.",
            "Send(.count);",
        ),
        K::Dot => entry(
            ".",
            "Selects a member from a receiver or an imported name from a module or script.",
            "let size = items.Length;",
        ),
        K::Colon if parent == K::ScriptDecl => entry(
            ":",
            "Introduces the parent script.",
            "script Tracker : Quest {}",
        ),
        K::Colon if parent == K::EnumDecl => entry(
            ":",
            "Specifies the underlying Int representation of an enum or flags type.",
            "enum Mode: Int { Manual = 0, Auto = 1 }",
        ),
        K::Colon if parent == K::FormDecl => word("form")?,
        K::Colon => entry(
            ":",
            "Introduces the declared type of a binding, parameter, property or function result.",
            "fn Next(i: Int): Int => i + 1;",
        ),
        K::Semicolon => entry(
            ";",
            "Terminates a statement or declaration. Omit it after a block's final expression to yield that value.",
            "fn Twice(n: Int): Int { n * 2 }",
        ),
        K::LParen | K::RParen if parent == K::ForStmt => word("for")?,
        K::LParen | K::RParen => entry(
            "()",
            "Groups an expression, declares parameters or supplies call arguments.",
            "let result = Twice(n + 1);",
        ),
        K::LBrace | K::RBrace if parent == K::MatchExpr => word("match")?,
        K::LBrace | K::RBrace if parent == K::ImportGroup => word("import")?,
        K::LBrace | K::RBrace if parent == K::EnumDecl => entry(
            "{}",
            "Lists named variants and their Int values. Separate the variants with commas.",
            "enum Mode: Int { Manual = 0, Auto = 1 }",
        ),
        K::LBrace | K::RBrace => entry(
            "{}",
            "Delimits a block. In a value-producing block the final expression supplies the result.",
            "let cost = if active { 2 } else { 1 };",
        ),
        K::Comma => entry(
            ",",
            "Separates items in a list, such as arguments or array elements.",
            "let pair = [first, second];",
        ),
        _ => return None,
    })
}
