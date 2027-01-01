//! Source-language explanations and examples shared by hover and completion.

pub(super) struct Entry {
    pub title: &'static str,
    pub description: &'static str,
    pub example: &'static str,
}

pub(super) fn entry(
    title: &'static str,
    description: &'static str,
    example: &'static str,
) -> Entry {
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
            "Groups constants, enums, flags, form references, event contracts and helper functions. A module has no instance or separate PEX.",
            "module Limits {\n    pub const Max: Int = 10;\n}",
        ),
        "import" => entry(
            "import",
            "Brings selected names into this script, impl or module fragment. Group members from the same owner in braces and use as to choose aliases.",
            "import Limits.{Min, Max as Limit};",
        ),
        "extension" => entry(
            "import extension",
            "Makes a global function callable on its first argument in this fragment. Instance methods take precedence.",
            "import extension ActorTools.IsAlive;\nif actor.IsAlive() { Report(); }",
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
            "export fn SetTarget(target: Actor?);",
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
            "Declares an externally implemented callable and exports its runtime name. Omit export and end the declaration with a semicolon.",
            "global native fn Refresh();",
        ),
        "inline" => entry(
            "inline",
            "Requires the compiler to expand a statically known function at each call. Recursive or dynamically dispatched calls cannot be forced inline.",
            "inline fn Twice(n: Int): Int => n * 2;",
        ),
        "fn" => entry(
            "fn",
            "Declares a function. A private expression body can infer the result. Use a semicolon for an empty implementation with no result.",
            "fn Twice(n: Int): Int => n * 2;",
        ),
        "event" => entry(
            "event",
            "A known callback supplies omitted parameter types and allows _ for unused slots. End an empty handler with a semicolon. Use export event with a full signature for a new external entry.",
            r#"event OnEffectStart(_, caster) { Debug.Trace($"Caster {caster}"); }"#,
        ),
        "property" => entry(
            "property",
            "Declares automatic storage, a computed getter, or manual accessors. An accessor can have narrower visibility.",
            "pub property IsEmpty: Bool => count == 0;",
        ),
        "state" => entry(
            "state",
            "Groups implementations active in a named state. Each signature must match its default declaration.",
            "state Busy {\n    event Reload();\n}",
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
            "Declares an Int mask. Each name represents zero or one bit. Use | for union, & for intersection and in to test all selected bits. Constant operations fold at compile time. Runtime operations require skse = true in [languages.reed] and the corresponding Math API.",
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
            "Binds a value once. Comma-separated conditional bindings run in order and share one else exit on the first failure.",
            "let actor = target, race = actor.GetRace() else return;",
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
        "guard" => guard(),
        "match" => entry(
            "match",
            "Evaluates the subject once and runs the first arm whose pattern and optional guard succeed. A final _ covers remaining values.",
            "let cost = match actions {\n    [TargetAction.Lethal] => 10,\n    [first, .., last] => Score(first, last),\n    _ => 0,\n};",
        ),
        "_" => entry(
            "_",
            "Matches every remaining value. An unguarded _ ends the match.",
            "match choice { start => Start(), _ => return, }",
        ),
        "else" => entry(
            "else",
            "Handles a failed condition or pattern. After let or guard, use return, break, continue or a block that exits on every path.",
            "let [choice] = ReadMenu() else return false;",
        ),
        "while" => entry(
            "while",
            "Repeats a block while its Bool condition is true. The condition runs before each iteration.",
            "while remaining > 0 {\n    remaining -= 1;\n}",
        ),
        "for" => entry(
            "for",
            "Iterates over an array or an Int range. The source is evaluated once. Loop bindings are immutable. Use for let to skip empty object slots and keep the original indices.",
            "for let (i, actor) in actors.Reversed() {\n    Inspect(i, actor);\n}",
        ),
        "in" => entry(
            "in",
            "Introduces a loop's array or range. In an expression, tests membership in a range, array, FormList or flags mask.",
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
            "let actor = slot else continue;",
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
            "Produces the runtime name of an exported instance function or event declared or inherited by this script. A typed module event lets RegisterForModEvent check the callback signature.",
            "RegisterForModEvent(SlppEvents.PlayerAdded, nameof(OnSceneAdd));",
        ),
        "stateof" => entry(
            "stateof",
            "Produces a declared or inherited state's runtime name. Qualify the state with its Reed script for a different receiver. GotoState and comparisons with GetState check ownership.",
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
        "conditional" => entry(
            "@conditional",
            "Exposes script storage to Creation Kit conditions. Mark both the script and an instance field or writable automatic property. Use @editor for editor configuration or @unmangled to preserve a field name.",
            "@conditional\nscript Tracker : Quest {\n    @conditional\n    @unmangled\n    var isReady: Bool;\n}",
        ),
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

pub(super) fn event_contract() -> Entry {
    entry(
        "event",
        "Associates a Mod event name with its callback parameters. Use the contract in RegisterForModEvent with nameof to check the handler. Enable skse = true in [languages.reed]. The sending mod determines the runtime payload.",
        r#"module SlppEvents {
    pub event PlayerAdded(actor: Form?, threadId: Int) = "PlayerTrack_Added";
}"#,
    )
}

pub(super) fn ignored_slot() -> Entry {
    entry(
        "_",
        "Keeps a known event parameter in the runtime signature without binding a local name. Supply one slot for every parameter.",
        r#"event OnEffectStart(_, caster) { Debug.Trace($"Caster {caster}"); }"#,
    )
}

pub(super) fn membership() -> Entry {
    entry(
        "in",
        "Tests an Int range, searches an array with Find, checks a FormList with HasForm or tests whether a mask contains all specified bits. Dynamic mask tests require skse = true in [languages.reed] and Math.LogicalAnd.",
        "if none in actors { return; }\nif (Extra.Hand | Extra.Foot) in mask { Report(); }",
    )
}

pub(super) fn reverse() -> Entry {
    entry(
        "Reversed()",
        "Visits an array or range in reverse order without creating a copy. Array indices keep their original values.",
        "for i in (0..count).Reversed() { Visit(i); }",
    )
}

pub(super) fn guard() -> Entry {
    entry(
        "guard",
        "Checks Bool conditions and let bindings in order. The first failure runs else, which must exit. Successful bindings are available to the following conditions and the rest of the block.",
        "guard let actor = target, !actor.IsDead() else return;\nInspect(actor);",
    )
}

pub(super) fn conditional_binding() -> Entry {
    entry(
        "if let",
        "Evaluates each binding once in order until one fails. Earlier bindings are visible to later initializers and the success branch.",
        "if let actor = target, race = actor.GetRace() {\n    Inspect(race);\n}",
    )
}

pub(super) fn match_guard() -> Entry {
    entry(
        "if",
        "Checks a Bool once after a pattern matches. The guard can use captured names. A false guard skips to the next arm. Guarded arms do not count toward exhaustiveness.",
        "match items { [a, b] if a == player => b, _ => none }",
    )
}

pub(super) fn pattern() -> Entry {
    entry(
        "[..]",
        "Checks a present array's length before reading slots. A name binds, _ skips one slot and .. skips any number. Write (player) to compare an existing local or parameter. Qualified constants such as Mode.Auto also compare values. Object slots remain nullable.",
        "let [1, _, .., current] = history else return;",
    )
}

pub(super) fn ignored_element() -> Entry {
    entry(
        "_",
        "Counts one slot toward the required length without reading it or introducing a name.",
        "if let [_, last] = items { Use(last); }",
    )
}

pub(super) fn empty_body() -> Entry {
    entry(
        ";",
        "Implements a function or event that does nothing and returns no result. A native declaration leaves the implementation to the runtime.",
        "state Disabled {\n    event OnUpdate();\n}",
    )
}

pub(super) fn interpolation() -> Entry {
    entry(
        "Interpolated String",
        "Evaluates each expression once, from left to right, and converts its result to String. Double the braces to insert a literal brace.",
        r#"let message = $"Item {{ {index + 1} }}";"#,
    )
}
