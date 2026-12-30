//! Source-language explanations and examples shared by hover and completion.
use folio_reed::SyntaxKind as K;

pub(super) struct Entry {
    pub title: &'static str,
    pub description: &'static str,
    pub example: &'static str,
}

fn entry(title: &'static str, description: &'static str, example: &'static str) -> Entry {
    Entry {
        title,
        description,
        example,
    }
}

pub(super) fn word(text: &str) -> Option<Entry> {
    declaration(text)
        .or_else(|| control(text))
        .or_else(|| value(text))
}

fn declaration(text: &str) -> Option<Entry> {
    Some(match text {
        "script" => entry(
            "script",
            "Declares a script and its instance storage. Each script produces one PEX. A colon introduces its parent.",
            "script Tracker : Quest {}",
        ),
        "impl" => entry(
            "impl",
            "Adds members to a Reed script in the same project. All parts share the script's private members.",
            "impl Tracker {\n    fn Reset() { count = 0; }\n}",
        ),
        "module" => entry(
            "module",
            "Groups constants, enums, flags, form references and functions for use in other code. A module has no instance or separate PEX.",
            "module Limits {\n    pub const Max: Int = 10;\n}",
        ),
        "import" => entry(
            "import",
            "Brings a name into the current script, impl or module fragment. Use as to choose a local alias.",
            "import Limits.Max as Limit;",
        ),
        "as" => entry(
            "as",
            "Converts a value to the specified type. A cast that can fail produces a nullable reference.",
            "let actor = target as Actor?;",
        ),
        "private" => entry(
            "private",
            "Restricts access to this script and its impl parts, or to this module. Members use private access by default.",
            "pub property Count: Int { private set; }",
        ),
        "pub" => entry(
            "pub",
            "Makes a member available to other Reed code. Use export for a Papyrus entry point.",
            "pub fn Clear() { count = 0; }",
        ),
        "export" => entry(
            "export",
            "Exposes a function, event or property to Papyrus under its runtime name. Reference inputs from Papyrus must allow none.",
            "export fn SetTarget(target: Actor?) {}",
        ),
        "override" => entry(
            "override",
            "Replaces an inherited function or event with a matching signature and inherited visibility.",
            "override event Reload() { parent.Reload(); }",
        ),
        "global" => entry(
            "global",
            "Declares a function that runs without a script instance. Call it through the script name.",
            "export global fn Twice(n: Int): Int => n * 2;",
        ),
        "native" => entry(
            "native",
            "Declares a callable implemented externally. End the declaration with a semicolon.",
            "export global native fn Refresh();",
        ),
        "inline" => entry(
            "inline",
            "Requires the compiler to expand a statically known function at each call. Recursive or dynamically dispatched calls cannot be forced inline.",
            "inline fn Twice(n: Int): Int => n * 2;",
        ),
        "fn" => entry(
            "fn",
            "Declares a function. Write its result type after the parameter list. A private expression body can infer the result.",
            "fn Twice(n: Int): Int => n * 2;",
        ),
        "event" => entry(
            "event",
            "Implements a known callback. Use export event to declare a new external event.",
            "event OnInit() { Refresh(); }",
        ),
        "property" => entry(
            "property",
            "Declares automatic storage, a computed getter, or manual accessors. An accessor can have narrower visibility.",
            "pub property IsEmpty: Bool => count == 0;",
        ),
        "state" => entry(
            "state",
            "Groups implementations active in a named state. Each signature must match its default declaration.",
            "state Busy {\n    event Reload() {}\n}",
        ),
        "auto" => entry(
            "auto",
            "Selects the initial named state of a script.",
            "auto state Ready {}",
        ),
        _ => return named_declaration(text),
    })
}

fn named_declaration(text: &str) -> Option<Entry> {
    Some(match text {
        "enum" => entry(
            "enum",
            "Declares a distinct set of named Int values. Use a qualified variant such as Mode.Auto. A match can cover every variant without a wildcard.",
            "enum Mode: Int { Manual = 0, Auto = 1 }\nfn DefaultMode(): Mode => Mode.Auto;",
        ),
        "flags" => entry(
            "flags",
            "Declares an Int mask. Each name represents zero or one bit. Combine flags of the same type with | and intersect them with &. Convert an Int mask explicitly with as.",
            "flags Access: Int { Read = 1, Write = 2 }\nconst Both = Access.Read | Access.Write;",
        ),
        "form" => entry(
            "form",
            "Names a plugin record by file, local FormID and target type. Each read calls Game.GetFormFromFile and yields a nullable reference. The record can be missing or have the wrong type.",
            "form Shield: Spell = \"Magic.esp\" @ 0x801;\nfn Resolve(): Spell? => Shield;",
        ),
        _ => return None,
    })
}

fn control(text: &str) -> Option<Entry> {
    Some(match text {
        "self" => entry(
            "self",
            "Refers to the current script instance. Global and module functions have no instance.",
            "self.Refresh();",
        ),
        "parent" => entry(
            "parent",
            "Calls the inherited implementation directly on the current instance.",
            "parent.Reload();",
        ),
        "let" => entry(
            "let",
            "Binds a value once. A local can infer its type. Add an exiting else block to unwrap a nullable reference.",
            "let actor = target else { return; };",
        ),
        "var" => entry(
            "var",
            "Declares a mutable binding. Initialize a local on every continuing path before reading it.",
            "var count = 0;\ncount += 1;",
        ),
        "const" => entry(
            "const",
            "Declares a compile-time value. A public constant requires an explicit type.",
            "const Max = 10;",
        ),
        "if" => entry(
            "if",
            "Checks a Bool or matches an if let binding. A value-producing if needs compatible branch results.",
            "let cost = if active { 2 } else { 1 };",
        ),
        "match" => entry(
            "match",
            "Evaluates the subject once and runs the first matching arm. Patterns can use literals, constants and local values. Cover all possibilities with a final _ or by listing every Bool or enum value.",
            "let cost = match level {\n    0 => 0,\n    1 | 2 => 10,\n    _ => 20,\n};",
        ),
        "_" => entry(
            "_",
            "Matches every remaining value. Use it alone in the last arm.",
            "match choice { start => Start(), _ => return, }",
        ),
        "else" => entry(
            "else",
            "Handles a failed condition or pattern. The else block of a let declaration must exit on every path.",
            "if active { Start(); } else { Stop(); }",
        ),
        "while" => entry(
            "while",
            "Repeats a block while its Bool condition is true. The condition runs before each iteration.",
            "while remaining > 0 {\n    remaining -= 1;\n}",
        ),
        "for" => entry(
            "for",
            "Iterates over an array or a half-open Int range. The source is evaluated once. Loop bindings are immutable, and object slots remain nullable.",
            "for (i, slot) in actors.rev() {\n    if slot == none { continue; }\n    Inspect(i, slot);\n}",
        ),
        "in" => entry(
            "in",
            "Separates a loop's bindings from its array or range. An array can bind both the original zero-based index and the current element.",
            "for i in 0..count { Visit(i); }",
        ),
        "break" => entry(
            "break",
            "Leaves the innermost for or while loop.",
            "if done { break; }",
        ),
        "continue" => entry(
            "continue",
            "Skips the rest of this iteration and starts the next one in the innermost loop.",
            "let actor = slot else { continue; };",
        ),
        "return" => entry(
            "return",
            "Exits the current function, event or accessor. Supply a value when a result is required.",
            "if count == 0 { return false; }",
        ),
        "defer" => entry(
            "defer",
            "Runs cleanup when control leaves the enclosing block, including return, break and continue. Reached defers run in reverse order. Forced VM termination can bypass cleanup.",
            "busy = true;\ndefer { busy = false; }\nOpenStation();",
        ),
        "nameof" => entry(
            "nameof",
            "Produces the runtime String name of an exported instance function or event declared or inherited by this script. The external callback signature still requires a separate check.",
            r#"RegisterForModEvent("SceneStart", nameof(OnSceneStart));"#,
        ),
        "stateof" => entry(
            "stateof",
            "Produces the runtime String name of a declared state. Qualify the name with its Reed script to refer to another script's state.",
            "GotoState(stateof(Ready));\nlet name = stateof(Tracker.Busy);",
        ),
        _ => return None,
    })
}

fn value(text: &str) -> Option<Entry> {
    Some(match text {
        "new" => entry(
            "new",
            "Allocates a one-dimensional array. Skyrim accepts a literal length from 1 to 128. Object slots start as none.",
            "let slots = new Actor[4];",
        ),
        "true" | "false" | "Bool" => entry(
            "Bool",
            "A Boolean value, either true or false. Ordinary conditions require a Bool. An if let condition tests a pattern.",
            "let ready: Bool = true;",
        ),
        "none" => entry(
            "none",
            "An absent object or array reference. Check a nullable value before accessing it.",
            "if target != none { target.Refresh(); }",
        ),
        "Int" => entry(
            "Int",
            "A signed 32-bit integer from -2,147,483,648 through 2,147,483,647. Write decimal digits or hexadecimal bits with a 0x prefix.",
            "let mask: Int = 0xFF;",
        ),
        "Float" => entry(
            "Float",
            "A single-precision, 32-bit floating-point number. Decimal fractions can be rounded when stored.",
            "let delay: Float = 1.25;",
        ),
        "String" => entry(
            "String",
            "Double-quoted text with escapes for newlines, tabs, quotes and backslashes. Skyrim's case-insensitive string cache can change runtime casing.",
            r#"let label: String = "Ready\nGo";"#,
        ),
        _ => return None,
    })
}

pub(super) fn annotation(text: &str) -> Option<Entry> {
    Some(match text {
        "hidden" => entry(
            "@hidden",
            "Hides the script in the Creation Kit. Member access remains a separate choice.",
            "@hidden\nscript Api;",
        ),
        "editor" => entry(
            "@editor",
            "Makes a writable automatic property configurable in the Creation Kit and preserves its runtime name.",
            "@editor\nproperty Target: Actor?;",
        ),
        "unmangled" => entry(
            "@unmangled",
            "Preserves a private field's exact name in PEX. When porting saved fields, also preserve the owning script and type.",
            "@unmangled\nvar isBusy: Bool;",
        ),
        _ => return None,
    })
}

pub(super) fn accessor(text: &str) -> Option<Entry> {
    Some(match text {
        "get" => entry(
            "get",
            "Defines how a property is read. A declaration with just a semicolon uses automatic storage.",
            "get => count;",
        ),
        "set" => entry(
            "set",
            "Defines how a property is written. A restricted automatic setter can omit the body.",
            "private set(next) { count = next; }",
        ),
        _ => return None,
    })
}

pub(super) fn alias() -> Entry {
    entry(
        "as",
        "Gives an imported name a local alias for this fragment.",
        "import Limits.Max as Limit;",
    )
}

pub(super) fn reverse() -> Entry {
    entry(
        "rev()",
        "Visits an array or range in reverse order without creating a copy. Array indices keep their original values.",
        "for i in (0..count).rev() { Visit(i); }",
    )
}

pub(super) fn conditional_binding() -> Entry {
    entry(
        "if let",
        "Evaluates the input once. A present reference or matching array introduces immutable bindings only in the success branch.",
        "if let actor = target {\n    actor.Enable();\n}",
    )
}

pub(super) fn pattern() -> Entry {
    entry(
        "[..]",
        "Matches a present array of exactly the indicated length. One .. can skip zero or more slots without copying. Object elements remain nullable.",
        "let [.., previous, current] = history else { return; };",
    )
}

pub(super) fn interpolation() -> Entry {
    entry(
        "Interpolated String",
        "Evaluates each expression once, from left to right, and converts its result to String. Double the braces to insert a literal brace.",
        r#"let message = $"Item {{ {index + 1} }}";"#,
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
            "Separates alternatives in a single match arm. Any one of them selects this arm.",
            "let free = match cost { 0 | 1 => true, _ => false };",
        ),
        K::Pipe => entry(
            "|",
            "Combines the set bits of two masks of the same flags type. Runtime operands require Math.LogicalOr.",
            "let both = Access.Read | Access.Write;",
        ),
        K::Amp => entry(
            "&",
            "Keeps the bits set in both masks of the same flags type. Runtime operands require Math.LogicalAnd.",
            "let canRead = (permissions & Access.Read) == Access.Read;",
        ),
        K::Arrow => entry(
            "=>",
            "Introduces an expression body whose value becomes the result.",
            "fn Next(i: Int): Int => i + 1;",
        ),
        K::DotDot if parent == K::ArrayPattern => pattern(),
        K::DotDot => entry(
            "..",
            "Forms a half-open Int range for a for loop. Includes the lower bound and excludes the upper bound. Evaluates each bound once.",
            "for i in 0..items.Length { Visit(i); }",
        ),
        K::Dot => entry(
            ".",
            "Selects a member from a receiver or an imported name from a module or script.",
            "let size = items.Length;",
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
