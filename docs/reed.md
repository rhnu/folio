# Experimental Reed language

Folio compiles Reed (`.reed`) and Skyrim Papyrus (`.psc`) to Skyrim SE PEX. Each language has its own grammar. You can use both in the same project.

The language is **experimental**. Its syntax, checks and generated internal names can change incompatibly between releases. Keep the source of every participating script and rebuild the project together. Use a stable Papyrus interface for external scripts.

## Language design principles

Reed favors a small set of rules that compose naturally in Skyrim scripts. **Experimental Reed makes no source compatibility guarantee.** Revise or remove existing syntax when a clearer rule covers its uses. Aim for one idiomatic way to express each operation. Keep distinctions that affect behavior, such as whether the timer in `Utility.Wait` or `Utility.WaitMenuMode` advances while a menu is open.

- **Start with real scripts.** Compare the proposed change with the clearest version using existing expressions, control flow, imports and [modules](#modules-and-inline-calls). Show what becomes easier to read or harder to get wrong, which cases still need explicit code and which older forms the change replaces.
- **Prefer composition.** Use the original SDK name for a direct call. Put reusable combinations in ordinary module functions. Add language rules when the compiler needs to understand something a function cannot express, such as a binding's scope, a checked runtime name or an evaluation that must be skipped. Keep the Creation Kit as the baseline and make extensions that introduce SKSE calls an explicit project choice.
- **Make names recognizable.** Use lowercase keywords and annotations. Follow Creation Kit conventions for new APIs. Use PascalCase for scripts, modules, types, states, properties, functions, methods and events. Use camelCase for parameters and locals. Preserve established acronyms and the exact spelling of external declarations. Reed resolves names case-sensitively. Naming conventions never rewrite identifiers.
- **Replace superseded forms together.** Remove the old spelling and migrate affected sources, compiler checks, formatting, editor support, examples and tests in the same change. Prior experimental use alone warrants no alias, compatibility mode or deprecation period.
- **Review runtime contracts separately.** A source rewrite can affect Papyrus callers, native bindings, CK records, [saved fields](#preserving-field-names) and [suspended functions](papyrus/runtime.md#instance-and-member-changes). Check their names, signatures and storage explicitly. Preserve evaluation order, call counts, state dispatch and suspension behavior when a rewrite promises equivalent behavior.

## A mixed project

Enable Reed in the [root manifest](architecture/project-model.md#experimental-reed-sources). The same switch works for Reed-only projects. The example uses the `Quest` type from the project's Creation Kit declarations.

```toml
[experimental]
reed = true
```

Reed includes [Creation Kit helpers](#built-in-modules) by default. For SKSE helpers, dynamic [flags](#flags) or [module events](#typed-modevent-registrations), add the following table to the root manifest.

```toml
[languages.reed]
skse = true
```

This optional table requires `experimental.reed = true`. The option defaults to `false`. Choose CK and SKSE declarations through the usual project dependencies. Explicit SDK calls use those declarations in either mode. The switch does not install SKSE or detect its presence in a running game.

Place these three files in the configured source directory, normally `Source/Scripts`.

**Inventory.reed** defines two scripts. The counter owns its stored value. The shop can ask the counter to spend a charge.

```text
script Charges : Quest {
    const MaxCharges = 3;
    export property Remaining: Int = MaxCharges {
        private set;
    }
}

script Shop : Quest {
    @editor
    property Counter: Charges?;

    export fn Buy(): Bool {
        let source = Counter else return false;
        source.TrySpend(1)
    }
}
```

**Spending.reed** adds a computed property and a function to `Charges`. The helper belongs to a compile-time module.

```text
impl Charges {
    import Limits;

    pub property IsEmpty: Bool => Remaining == 0;

    pub fn TrySpend(amount: Int): Bool {
        if !Limits.CanSpend(amount, Remaining) {
            return false;
        }

        let next = Remaining - amount;
        Remaining = next;
        true
    }
}

module Limits {
    pub fn CanSpend(amount: Int, available: Int): Bool =>
        amount > 0 && amount <= available;
}
```

**Legacy.psc** reads the exported property.

```papyrus
ScriptName Legacy extends Quest

Int Function GetRemaining(Charges counter)
    return counter.Remaining
EndFunction
```

Run `folio check` for semantic and target diagnostics, then `folio build` to generate `Charges.pex`, `Shop.pex` and `Legacy.pex`. A missing `Counter` makes `Buy` return false. The `impl` can modify `Remaining`. Folio rejects a write from either `Shop` or `Legacy`, and a call to `TrySpend` from Papyrus.

## Files and names

Use braces around **every** declaration in a file with several top-level declarations. A single declaration can instead own the rest of its file.

```text
impl Charges;

import Limits.CanSpend as Allowed;

fn CanSpendOne() => Allowed(1, Remaining);
```

The same file-scoped form works for `script Example;` and `module Helpers;`. It cannot be mixed with top-level blocks. An import belongs to its own declaration. A local binding or visible member with the same name as a module or script takes precedence in a qualified expression. Two parts of a script may use the same alias for different global functions or constants.

Group several members from one owner with `import Debug.{Trace, Notification as Notify};`. Each member can have its own alias. The final comma is optional. A group has the same visibility and conflict rules as individual imports.

- Declare each script once. The primary declaration sets the name, parent and instance storage. A file may also contain unrelated declarations.
- An `impl` contributes to a Reed script in the same root project. It may add functions, events, states, constants and computed or manual properties. A dependency or Papyrus source cannot supply the missing primary.
- Use exact spelling, including names from Papyrus APIs, types, parameters and argument labels. Papyrus callers keep case-insensitive lookup. Script names, state names and exported interfaces must be distinguishable in Skyrim's case-insensitive namespaces.
- Whitespace and line breaks separate tokens. Use `//` and `/* ... */` for comments. End ordinary statements with a semicolon. A block's final expression supplies its value when the semicolon is absent.

## Access, properties and storage

| Declaration | Same script and all its parts | Other Reed scripts | Papyrus source |
| --- | --- | --- | --- |
| No modifier or `private` | Yes | No | No |
| `pub` | Yes | Yes | No |
| `export` | Yes | Yes | Yes |

The table applies to functions with Reed bodies and to properties. Fields are private. Constants, enumerations and form references may be private or `pub`. Use `global fn` for a function that needs no script instance. A native declaration supplies an external entry point and ends with a semicolon. Both forms export their runtime name automatically. An explicit visibility modifier is an error.

End an intentionally empty procedure or event with `;`. For example, `export event OnSignal(code: Int);` defines an empty handler in the default state. The handler remains callable and a state can replace it. A procedure such as `fn Ignore();` also has a real implementation. Only `native` delegates the implementation to an external binding. A function with a result must supply a value. Use a block for statements or a comment explaining the behavior.

```text
script Device;

native fn Reset();
global native fn FindDevice(id: Int): Device?;
```

A property has automatic storage by default. A declaration such as `private set;` narrows one accessor while retaining writable storage. A `=>` property computes a value on each read. With manual accessors, implement each available accessor and keep any storage in the primary declaration.

```text
script Meter {
    var stored: Int = 0;
    export property Count: Int {
        get => stored;
        private set(next) { stored = next; }
    }
    pub fn Clear() { Count = 0; }
}
```

Use `@editor` on a writable automatic property to preserve its name and make it configurable in the Creation Kit. This annotation is independent of source visibility. The runtime property name stays reserved in descendants of either language, even with different capitalization or a private parent property. Other properties are hidden from the editor. The compiler enforces access using project declarations. A PEX file alone cannot describe all three access levels or prevent name-based calls in the game.

### Creation Kit conditions

Use `@conditional` on the script and on each stored value that CK conditions should inspect. An automatic property's backing variable receives the flag. A computed property or a manual accessor has no such storage. The annotation leaves access, editor visibility and name generation unchanged.

```text
@conditional
script Progress : Quest;

@conditional @unmangled
var started: Bool;

@conditional @editor
export property StageNumber: Int;
```

### Preserving field names

Reed normally generates an internal name for each private field. When porting a Papyrus variable such as `Bool isBusy`, use `@unmangled` to keep the exact field name in PEX so existing saves can still refer to it.

```text
script Station : Quest {
    @unmangled
    var isBusy: Bool;
}
```

The annotation applies to instance `var` and `let` declarations in a primary `script`. The field stays private. Its name must be a valid Papyrus identifier and pass Skyrim's case-insensitive name checks. For example, two unmangled fields named `isBusy` and `IsBusy` in one script conflict.

Keep the owning script, field spelling and type consistent with the old PEX. Adding or removing the annotation changes the storage name. Renaming an annotated field also changes it. See [saved variables and running functions](papyrus/runtime.md#instance-and-member-changes) for the limits of save compatibility.

## Expressions and types

```text
impl Shop;

fn GetCost(actor: Actor?): Int {
    let target = actor else return 0;
    let multiplier = if target.IsInCombat() { 2 } else { 1 };
    target.GetLevel() * multiplier
}
```

Use `let` for a binding that cannot be reassigned, `var` for a mutable binding and `const` for a compile-time value. A local must be initialized on every continuing path before use. Instance initializers and parameter defaults require representable compile-time values.

- Local bindings and private constants can infer their type. Parameters, fields, properties and public constants require an explicit type, except for parameters supplied by a known [event contract](#events-inheritance-and-states).
- Use `: Type` after the parameter list for a value result. Only a private `=>` function can infer a value result. Annotate recursive functions when inference cannot determine a type. Omit the result type for a procedure.
- Ordinary conditions require `Bool`. An [`if let`](#conditional-bindings-and-array-patterns) condition tests a binding instead. The two continuing arms of a value-producing `if` must have a common type. A `return` inside an expression exits the function.
- In a call, put positional arguments before named arguments. `Allowed(available = Remaining, .amount)` means `Allowed(available = Remaining, amount = amount)`. The name after `.` must be a readable value in scope and match a parameter exactly. Use `amount = next + 1` for a longer expression. Arguments run once in written order.
- Use `Int`, `Float`, `Bool`, `String`, script names and one-dimensional arrays such as `Int[]`. Allocate with `new Int[8]`. Skyrim's array length and storage limits still apply. Object array slots may contain `none`.

### Array literals and interpolation

```text
script Roster;

fn Pair(first: Actor?, second: Actor?): Actor[] => [first, second];

fn Describe(slot: Int, name: String): String =>
    $"Slot {slot + 1} holds {{ {name} }}";
```

An array literal allocates a fresh one-dimensional array on each evaluation. Initializers run once, left to right. The Skyrim target accepts 1 through 128 elements, just like `new T[n]`. A destination type can supply the element type, as in `let slots: Actor[] = [none, none];`. Otherwise the elements must have a common type. For example, `[1, 2.5]` infers `Float[]`. Empty literals, nested arrays and untyped lists containing only `none` are invalid.

An interpolated string starts with `$"`. Write an expression inside each pair of braces. Use `{{` and `}}` for literal braces. Expressions run once in written order and follow the same conversion rules as `as String`. A bare `none` and a call with no result cannot be interpolated. Ordinary `+` still requires compatible operands. Array literals and interpolation are runtime expressions for use inside callable bodies.

### Iteration

```text
script RosterReader;

fn Inspect(input: Actor[]?) {
    let actors = input else return;
    for let (index, actor) in actors.Reversed() {
        guard actor.Is3DLoaded() else continue;
        if actor.IsDead() { break; }
        Debug.Trace($"Actor {index} is level {actor.GetLevel()}");
    }
}

fn Fill(values: Int[], limit: Int) {
    for i in 0..values.Length {
        if i >= limit { break; }
        values[i] = i;
    }
}
```

- Use `for value in items` for elements or `for (index, value) in items` for zero-based indices and elements. Loop bindings are immutable and visible only inside the body. Object slots remain nullable. Check an absent array before iteration.
- Use `for let actor in actors` to skip `none` and bind a present `Actor`. The indexed form keeps the original array index even when skipping slots or traversing in reverse. `for let` requires a present array of objects. For scalar arrays and integer ranges use ordinary `for`.
- Reed evaluates the array expression and length once. Each iteration reads the current slot of that array. Writes through aliases to later slots are visible. Reassigning the original variable does not redirect the loop.
- `for i in start..end` evaluates both `Int` bounds once, from left to right. It includes `start`, excludes `end`, and skips the body if `start >= end`. Use `start..=end` to include both bounds. Equal bounds give one iteration in a closed range. Descending bounds give no iterations.
- Use `items.Reversed()`, `(start..end).Reversed()` or `(start..=end).Reversed()` as the loop source to visit the same indices in reverse order. This preserves array indices and allocates no reversed copy. This use of `.Reversed()` is confined to a `for` header. A script method named `Reversed` remains an ordinary method call.
- Inside a `for` or `while` body, `break;` leaves the innermost loop and `continue;` starts its next iteration. Either can exit a `let ... else` guard. The words `for`, `in`, `break` and `continue` are reserved.

### Match and enumerations

```text
script Menu;

pub enum Choice: Int {
    Cancel = -1,
    Add = 0,
    Remove = 1,
}

fn Delta(action: Choice): Int => match action {
    Choice.Cancel => 0,
    Choice.Add => 1,
    Choice.Remove => -1,
};

fn IsEdit(id: Int): Bool => match id {
    Choice.Add | Choice.Remove => true,
    _ => false,
};

fn Apply(id: Int, add: Int, remove: Int, count: Int): Int {
    var next = count;
    match id {
        add => next += 1,
        remove => { if next > 0 { next -= 1; } }
        _ => return count,
    }
    next
}
```

A `match` evaluates its subject once and takes the first matching arm. Each pattern compares the saved value with a literal, constant, enum member, parameter or initialized local. Use a local for a menu ID obtained at runtime. Use `|` between alternatives and a final `_` for all remaining values. Repeating a pattern already covered by an unguarded arm is an error, as is any arm after complete coverage. For string patterns, duplicate detection ignores ASCII case, so `"Yes"` and `"yes"` cover the same value. Every match must cover its subject. A `Bool` or an ordinary enum can omit `_` when all values are listed. An arbitrary `Int` still needs a fallback even if its known values come from an enum.

Put `if` before `=>` to test a `Bool` after a pattern succeeds. The first matching alternative supplies the bindings. A false guard continues at the next arm. A guarded arm never counts toward exhaustive coverage, even when its pattern is `_`. For example, `Choice.Add if count > 0 => count` can precede an unguarded `Choice.Add => 0`.

An arm accepts an expression, a block, an assignment or a direct `return`, `break` or `continue`. Separate arms with commas. The comma after a braced body is optional. Continuing arms must have compatible results. A block with statements and no tail supplies no value. A loop transfer targets the enclosing loop. An unguarded `none` arm excludes that case from later arms for a nullable local that still holds the original subject.

Each `enum` declares a distinct type. Specify `Int` and a unique value for each member using integer literals or constant arithmetic on them. A field without an initializer or an array created by `new` needs a zero member. Otherwise initialize it explicitly. Declare an enum, flags type or form in a `script`, `impl` or `module`. Use `pub` to share it. A caller can use `Menu.Choice.Add` or `import Menu.Choice;` to use `Choice` in types and expressions.

Enums and flags use integers in PEX. Keep Papyrus interfaces and editor properties typed as `Int`. A named value converts to `Int` when required. Separate enum types cannot be interchanged. To handle an external integer, match it against named values and decide how to handle the fallback. A cast from `Int` to a closed enum is invalid.

### Flags

```text
script AccessCheck;

flags Access: Int {
    Empty = 0,
    Read = 1,
    Write = 2,
}

const Both = Access.Read | Access.Write;

fn CanRead(bits: Int): Bool {
    let mask = bits as Access;
    Access.Read in mask
}

fn GrantWrite(bits: Int): Access {
    var mask = bits as Access;
    mask |= Access.Write;
    mask &= Both;
    mask
}
```

A flag is zero or a single bit. Combine or intersect masks of the same type with `|` or `&`. Intersection binds more tightly. An explicit cast from `Int` keeps all bits, including unknown bits. A match on a mask requires a fallback. In a pattern write `(Access.Read | Access.Write)` to match the combined constant, or `Access.Read | Access.Write` to match either individual value.

Folio folds constant masks and membership tests without an SDK. Runtime masks require `skse = true` and the matching SDK declarations and implementations. Union uses `Math.LogicalOr`. Intersection and membership use `Math.LogicalAnd`. Each compound assignment evaluates the target receiver or array and index once, reads the current value, evaluates the right side and writes back once.

### Membership

`item in collection` produces a `Bool`. Use `item !in collection` to negate the same test. Write `!in` as one token. Each operand runs once, from left to right. Check a nullable collection before using it. Both operators share the precedence of equality.

| Example | Meaning |
| --- | --- |
| `none in actors` | An object array has an empty slot. The array search starts at index zero and succeeds when `Find` returns a nonnegative index. Use `Find` or `RFind` directly when the index matters. |
| `spell in allowed` | For a `FormList`, call the selected CK instance method `allowed.HasForm(spell)`. The item must be assignable to `Form?`. |
| `Both in mask` | The two operands share a flags type. All bits in `Both` must be present in `mask`. A zero mask on the left always matches. |
| `index !in 0..items.Length` | The index is negative or at least the array length. |
| `level in 1..=10` | The level is between 1 and 10, inclusive. |

An integer range can appear in a [loop](#iteration) or on the right of a membership test. It allocates no object. Membership evaluates the item first, then the lower bound. If the item is below that bound, the upper bound is skipped for both operators. Otherwise the upper bound runs once. Parenthesize an endpoint that needs a fallback, as in `index in 0..(items?.Length ?? 0)`.

### Typed form references

```text
script Rewards;

form Ward: Spell = "Rewards.esp" @ 0x801;

fn Give(player: Actor) {
    let spell = Ward else return;
    player.AddSpell(spell);
}
```

Declare the target as `Form` or a script derived from it. Supply a constant plugin filename ending in `.esp`, `.esm` or `.esl` and a plugin-local integer FormID from 1 through `0xFFFFFF`. Omit load-order bits. The project must provide `Game.GetFormFromFile(Int, String)` returning `Form`.

Each read calls the lookup and casts the result to the declared type when needed. Reading `Ward` therefore yields `Spell?`. A missing plugin, missing record or failed cast can produce `none`. Folio checks the declaration and SDK signature. It does not read plugin records or establish load order. Use a local to share one lookup across several operations. The declaration itself creates no saved field.

### Nullable references

An `Actor[]` holds `Actor?` slots. Both `actors.Find(none)` and `actors.RFind(none)` can locate an empty slot. They also accept an `Actor` or `Actor?` as the search value. The start index is always an `Int`, and arrays of `Int`, `Float`, `Bool` or `String` require a non-null search value. If the array itself can be absent (`Actor[]?`), check it first or use `actors?.Find(none) ?? -1`.

Use `Actor?` or `Actor[]?` when a reference can be absent. Uninitialized reference storage requires a nullable type. Papyrus callers can pass `None`, so script and array inputs to exported functions, events and writable properties must use `?`. Check the input before passing it to a Reed helper that requires a present value. A getter with a restricted setter can still return a non-null reference. A dynamically dispatched exported method can run a Papyrus override. Its reference result is nullable at the call site. A cast that can fail also produces a nullable reference.

Direct `parent` calls and global functions with Reed bodies preserve their declared result types. Reference results from native and Papyrus APIs are nullable by default. A selected [SDK declaration](architecture/project-model.md#declaration-model) can guarantee a present result for a global or `parent` call, or require a present argument. Hover shows the source and version of the contract. Mutable object array slots remain nullable.

A local checked against `none` can be used as present on the matching path. Reassignment invalidates this fact. Store a property read in a local to check and reuse the same value. Use `let player = CK.AsPlayer(caster) else return;` when a missing value only needs an early exit. A single `return` with or without a value, `continue` or `break` can follow `else` directly. Use a block for logging or other work before leaving. Every path through it must exit.

```text
script StorageReader {
    @editor
    property Storage: Meter?;

    pub fn Count(): Int => Storage?.Count ?? 0;
    pub fn Clear() { Storage?.Clear(); }
}
```

A safe access evaluates its receiver once. A missing receiver skips the arguments as well as the call. Use `??` to supply a default. Only references and arrays can carry `none` on this target. Supply the default immediately when using the scalar result of a safe access. A call whose result is discarded needs no default.

Use `items?[i]` to read from a present or nullable array. Reed evaluates the array once. An absent array skips the index. Otherwise the index runs once, and only an index in `0..items.Length` reads a slot. A missing array, a negative or out-of-bounds index, and an empty object slot all yield `none`. Supply an immediate `??` default for scalar elements. A default runs only when needed. Use ordinary `[]` for writes and for reads that rely on an already checked index.

```text
script RosterLookup;

fn At(actors: Actor[]?, index: Int): Actor? => actors?[index];
fn Score(scores: Int[]?, index: Int): Int => scores?[index] ?? 0;
fn Level(actors: Actor[]?, index: Int): Int => actors?[index]?.GetLevel() ?? 0;
```

Use `??=` to fill a nullable variable, property or object array slot only when it holds `none`. The target must be readable and writable. Its receiver, index and current value are evaluated once. A present value skips both the fallback and the write. The operation is not atomic. If the fallback can return `none`, the stored result can still be absent.

```text
script PartyCache;

var cachedPlayer: Actor?;

fn Fill(slots: Actor[], index: Int) {
    if index !in 0..slots.Length { return; }
    cachedPlayer ??= Game.GetPlayer();
    slots[index] ??= cachedPlayer;
}
```

### Conditional bindings and array patterns

Use `if let` when both paths can continue. A single name tests a nullable reference and binds its present value only in the success block. The initializer runs once. You can chain `else if let` or return a value from the branches.

Separate bindings with commas after a single `let` or `if let`. Each initializer runs at most once, from left to right. A successful binding is visible to later initializers. The first absent reference or failed pattern skips the remaining initializers and takes the common failure path. That path sees the outer scope. Names must be distinct within the list. A declaration with more than one binding requires an exiting `else`.

Use `guard` to mix `Bool` conditions and bindings. Write `let` before each binding. Each clause runs only after all earlier clauses succeed, and each successful test can narrow what follows. The first failure takes the shared `else`. Every path in `else` must leave the current block by returning or transferring control to an enclosing loop. End a direct exit with `;`. A braced `guard` ends at `}`. The word `guard` is reserved.

```text
script PartyCheck;

fn Eligible(actors: Actor[]?, index: Int, minimum: Int): Bool {
    guard minimum > 0,
        let actor = actors?[index],
        actor.Is3DLoaded(),
        !actor.IsDead()
    else {
        Debug.Trace("Cannot check this participant");
        return false;
    }
    actor.GetLevel() >= minimum
}
```

```text
script RosterReader;

fn Describe(actor: Actor?): String =>
    if let member = actor { $"Level {member.GetLevel()}" } else { "Empty slot" };

fn DescribeFirst(input: Actor[]?): String {
    let [slot, ..] = input, actor = slot else return "Missing actor";
    Describe(actor)
}

fn SameRace(left: Actor?, right: Actor?): Bool =>
    if let a = left?.GetRace(), b = right?.GetRace() { a == b } else { false };

fn ShowPair(actors: Actor[]?) {
    if let [first, second] = actors {
        Debug.Trace($"{Describe(first)} and {Describe(second)}");
    }
}

fn Changed(history: String[]?): Bool {
    let [.., previous, current] = history else return false;
    previous != current
}
```

Array patterns work in `let … else`, `if let`, `guard let` and `match`. A missing array fails an array pattern. Without `..`, the length must match exactly. A single `..` skips zero or more slots at the beginning, middle or end. For instance, `[first, .., last]` requires at least two slots. No slice is allocated. Reed checks the length before reading any slots. Each pattern reads the selected values once in source order.

Inside the brackets, a bare identifier introduces an immutable binding. Names must be distinct. Object slots keep their nullable type. Use `_` to skip one slot without reading it. A literal, a qualified constant such as `Action.Open` or a parenthesized constant such as `(Ok)` tests its value. A parenthesized parameter or initialized local such as `(player)` compares with the value in the surrounding scope. Only bare names introduce new bindings.

```text
script MenuResult;

enum Action: Int { Open = 1, Close = 2 }

fn Opens(result: Int[]?): Bool {
    let [Action.Open] = result else return false;
    true
}

fn Selected(result: Int[]?): Int => match result {
    [Action.Open, id] => id,
    [Action.Close] | [0] => -1,
    _ => -2,
};
```

With `let [_, id] = input else return;`, a successful match makes `id` available to the rest of the enclosing block. In `if let` and `match`, new names are visible only in the successful branch, including its arm guard. Alternatives joined with `|` must bind the same names with matching types. Their positions can differ. `[..]` matches every present array, so `none` and `[..]` together cover a nullable array.

```text
script PartyLookup;

fn Partner(actors: Actor[]?, player: Actor): Actor? => match actors {
    [(player), other] | [other, (player)] if other != player => other,
    _ => none,
};
```

### Deferred cleanup

```text
script Station;

var busy: Bool;

fn Request(target: ObjectReference?) {
    if busy { return; }
    busy = true;
    defer { busy = false; }

    let station = target else return;
    station.Activate(Game.GetPlayer());
}
```

Reaching `defer` registers a block for the end of its enclosing scope. The most recently reached cleanup runs first. Returning leaves all active scopes in the function. A `break` or `continue` leaves only the scopes inside the affected loop. Each iteration gets its own cleanups. Return and block result expressions are evaluated before cleanup.

The block uses names visible at registration and reads their values at exit. Initialize any local it reads before registering it. Check mutable nullable references again inside the block, or capture a present value in a `let`. The block cannot return, yield a value or jump to an enclosing loop. It may use loops of its own. Forced VM termination can bypass cleanup.

## Events, inheritance and states

```text
script Lifecycle : Quest {
    event OnInit() { GotoState(stateof(Ready)); }
    export event Reload();

    state Ready {
        event Reload() { GotoState(""); }
    }
}

script Child : Lifecycle {
    override event Reload() { parent.Reload(); }
}
```

Use `event` for a known engine callback. Folio checks lifecycle signatures and looks up other callbacks in the selected engine declarations. For example, `ActiveMagicEffect` supplies `OnEffectStart(target: Actor?, caster: Actor?)`. Declare a new external entry with `export event`. A PEX-derived callable may lack its event or function classification. Supply a source declaration or an appropriate declaration bundle to resolve the contract.

An implementation with a known contract can omit parameter types. Keep every slot in order. A local name such as `caster` binds that slot, while `_` discards it locally. The shorthand preserves the contract's parameter names and types in the external signature. New exported events require explicit names and types.

```text
script PlayerEffect : ActiveMagicEffect;

event OnEffectStart(_, caster) {
    let player = CK.AsPlayer(caster) else return;
    Debug.Trace($"Player level {player.GetLevel()}");
}
```

An inherited implementation requires `override fn` or `override event` and inherits visibility. A state implementation uses the matching declaration without a visibility or override modifier. Use `auto state` to select an initial state. `parent` qualifies an inherited method call.

### Checked runtime names

```text
script Listener : Quest {
    event OnInit() {
        RegisterForModEvent("SceneStart", nameof(OnSceneStart));
    }

    export event OnSceneStart() {
        GotoState(stateof(Active));
    }

    state Active {}
}
```

In a callable body, `nameof` resolves an exported instance function or event. `stateof` resolves a declared state. Both accept a script name or imported script alias, including selected Papyrus scripts and declaration dependencies. Omit the qualifier for the current script. Lookup follows inheritance and uses the exact source or API spelling. For example, `nameof(Listener.OnSceneStart)` refers to the exported event above. A declared state with no methods is still a valid reference.

Use `other.GotoState(stateof(Listener.Active))` when `other` is a `Listener` or a descendant. The same owner check applies to either side of `==` and `!=` with `GetState()`. Immutable local aliases retain this check. Dynamic strings are still allowed. Use `GotoState("")` for the unnamed state.

Both expressions compile to the exact runtime `String`. They never invoke a callback or change the current state. Navigation and verified rename follow the references. Review external consumers and ordinary strings separately.

### Typed ModEvent registrations

With `skse = true`, a module can describe the event name and ordered payload supplied by another mod. Pass the declaration directly to the SKSE `RegisterForModEvent` method and use `nameof` for the receiving event.

```text
module SceneEvents {
    pub event Started(actor: Form?, threadId: Int) = "SceneStarted";
}

script SceneListener : Quest {
    event OnInit() {
        RegisterForModEvent(SceneEvents.Started, nameof(OnSceneStart));
    }

    export event OnSceneStart(actor: Form?, threadId: Int) {
        Debug.Trace($"Scene {threadId} started");
    }
}
```

Folio checks the receiver, callback kind, parameter count and ordered types. A qualified callback must also belong to the receiver or an ancestor. Registration still passes two strings. Use `UnregisterForModEvent(SceneEvents.Started)` to remove that subscription. The script controls when to register and unregister. The sender defines the actual wire name and payload, so use its exact spelling and types. Ordinary string registrations remain available for dynamic names and carry no payload contract.

In VS Code, completion inside `nameof` uses the selected event contract. If the receiver needs a new handler, use the quick fix on the unresolved name to insert an `export event` with the ordered parameters and a semicolon. In a state, event completion inserts the implementation header using the existing contract.

## Modules and inline calls

A module can contain constants, enumerations, form references, functions and optional [event contracts](#typed-modevent-registrations). Use `pub` to make them available outside that module. Its functions run in the consuming script. Small calls normally expand in place. A larger or recursive helper can remain as one generated global function shared within that script.

Use `inline` to require expansion. Mandatory expansion must have a statically known target and fit the compiler budget. Recursive mandatory calls, dynamic dispatch and state replacements are errors. On a script, this feature is restricted to private functions with bodies. Arguments are evaluated once, and a return in an expanded function returns to its caller.

### Extension imports

Use `import extension` to call an accessible module function or script global on its first argument. Papyrus globals work directly. The import applies only in its own `script`, `impl` or `module` fragment.

```text
module ActorTools {
    pub fn Alive(actor: Actor): Bool => !actor.IsDead();
    pub fn MeetsLevel(actor: Actor, minimum: Int = 1): Bool =>
        actor.GetLevel() >= minimum;
}

script Recruitment {
    import extension ActorTools.{Alive as IsAlive, MeetsLevel};

    fn Eligible(actor: Actor): Bool =>
        actor.IsAlive() && actor.MeetsLevel(minimum = 10);
}
```

`actor.IsAlive()` calls `ActorTools.Alive(actor)`. A single import can use `import extension ActorTools.Alive as IsAlive;`. The static spelling stays available. To use a bare function name, add an ordinary import. No method is added to the receiver's PEX.

The receiver runs once before the written arguments. Those arguments keep their original labels, defaults and evaluation order. Use `actor?.MeetsLevel() ?? false` for a nullable receiver. An absent receiver skips the call and its arguments. Use the static spelling to pass `none` deliberately to an API that accepts it.

Instance methods and built-in operations take precedence. Reed selects an extension by the imported name and an assignable first parameter. If more than one matches, give them distinct aliases. The remaining arguments do not select between candidates.

Completion after `.` or `?.` lists applicable imports under their local names. Go to Definition follows an alias to the original function. Signature help accounts for the implicit first argument. For a shorthand argument, jump from the dot to the parameter or from the name to the value. Renaming one of them expands the argument when their spellings diverge.

### Sharing module sources

Add a [Reed dependency](architecture/project-model.md#dependency-inputs) in each consuming project. The path can select one `.reed` file or a directory of modules.

```toml
[[dependencies]]
name = "shared"
kind = "reed"
path = "../Shared/Rules.reed"
```

Use ordinary module names and `import` declarations in code. The dependency name identifies its source in the project. Only `module` declarations are allowed in the shared input. Each consumer supplies its own SDK and language settings. Changes to shared implementations participate in the build fingerprint. Shared sources produce no standalone PEX.

### Built-in modules

Folio ships [read-only Reed sources](../modules/compiler/analysis/src/library/) that follow the same qualification and import rules. A project owner with the same exact name takes precedence. Built-in modules produce no standalone PEX. A project that never uses a helper needs no SDK declarations for that helper.

| Availability | Member | Behavior |
| --- | --- | --- |
| Reed | `CK.AsPlayer(target: ObjectReference?): Actor?` | Returns `none` for a missing target. Otherwise calls `Game.GetPlayer()` once and returns the player on an identity match. Always expands inline. |
| Reed | [`Numbers`](../modules/compiler/analysis/src/library/Numbers.reed) | `Min`, `Max` and inclusive `Clamp` use the first parameter’s `Int` or `Float` type. Pass the lower bound first, with `minimum <= maximum`. |
| Reed | [`Arrays`](../modules/compiler/analysis/src/library/Arrays.reed) | `IsEmpty` accepts any typed array. `ContainsNone`, `FirstOrNone`, `LastOrNone` and `CountPresent` operate on object arrays. |
| Reed | [`Actors`](../modules/compiler/analysis/src/library/Actors.reed) | `IsAlive` checks `!IsDead()`. `IsPlayer` compares identity. `IsHumanoid` checks the race for `ActorTypeNPC`. `IsStanding` and `IsAwake` check the sit and sleep states. `IsAvailable` requires loaded 3D and a living, enabled actor. |
| Reed | [`ActorValues`](../modules/compiler/analysis/src/library/ActorValues.reed) | Actor value names such as `Health`, `Magicka` and `Stamina` for calls such as `actor.GetActorValue(ActorValues.Health)`. |
| Reed | [`CombatStates`](../modules/compiler/analysis/src/library/CombatStates.reed) | `OutOfCombat`, `InCombat` and `Searching` for `Actor.GetCombatState`. |
| Reed | [`SitStates`](../modules/compiler/analysis/src/library/SitStates.reed), [`SleepStates`](../modules/compiler/analysis/src/library/SleepStates.reed) | Sitting and sleeping states, including `Standing` and `Awake`. |
| Reed with SKSE | [`Menus`](../modules/compiler/analysis/src/library/Menus.reed) | Menu names such as `Dialogue` and `Crafting` for `UI.IsMenuOpen`. |
| Reed with SKSE | [`CameraStates`](../modules/compiler/analysis/src/library/CameraStates.reed) | Skyrim SE camera state IDs for `Game.GetCameraState()`, including `Dragon`. |
| Reed with SKSE | [`Keys`](../modules/compiler/analysis/src/library/Keys.reed) | Physical keyboard, mouse and gamepad codes such as `Keys.E` and `Keys.GamepadA`. |
| Reed with SKSE | [`ControlNames`](../modules/compiler/analysis/src/library/ControlNames.reed) | Logical controls such as `ControlNames.Activate` for `Input.GetMappedKey`. |
| Reed with SKSE | [`Forms`](../modules/compiler/analysis/src/library/Forms.reed) | `GetLocalFormID` and `GetPluginName` distinguish regular and light plugins. Runtime-created forms return `0` and `""`. `GetEditorID` also requires the `PO3_SKSEFunctions.GetFormEditorID` declaration and powerofthree’s Papyrus Extender at runtime. |
| Reed with SKSE | [`Strings`](../modules/compiler/analysis/src/library/Strings.reed) | `Contains`, `StartsWith` and `EndsWith` use case-insensitive `StringUtil.Find` and accept an empty pattern. `Trim` strips ASCII spaces and codes 9–13. `ToLower` attempts ASCII lowercase. |

```text
import extension Numbers.{Min, Max, Clamp};
import extension Arrays.FirstOrNone;

fn Limit(requested: Int, available: Int): Int => requested.Min(available);
fn Level(actor: Actor): Int => actor.GetLevel().Max(1);
fn Weight(value: Float): Float => value.Clamp(0.0, 1.0);
fn Leader(actors: Actor[]): Actor? => actors.FirstOrNone();
```

The built-in signatures use `Number`, `Element` and `ObjectElement` to describe related types. Only these library functions select a concrete signature from the first parameter. Named arguments can supply it last. Object array endpoints preserve the element type. They return `none` for an empty slot without scanning ahead. Pass a typed nullable array to the static calls to handle a missing array. It counts as empty with zero present elements, no missing slots and no endpoints.

[SKSE string operations](https://github.com/ianpatt/skse64/blob/master/skse64/PapyrusStringUtil.cpp) use byte offsets. Papyrus can reuse the spelling of an existing string when interning it, so `ToLower` cannot guarantee display casing. Use the search helpers directly for case-insensitive matching. [SKSE math](https://github.com/ianpatt/skse64/blob/master/skse64/PapyrusMath.cpp) supplies the unsigned shifts for form IDs. [Game](https://github.com/ianpatt/skse64/blob/master/skse64/PapyrusGame.cpp) supplies plugin names by index.

Use the SDK names for direct calls. For example, write `UI.IsMenuOpen(Menus.Dialogue)`. The SKSE script name remains available to the project's own SDK declarations.

### Inspecting a call

Hover over the name at a call site to see how that script uses a helper. The editor reports required or automatic expansion, or why the compiler kept a shared helper. External global call counts cover reachable sites after expansion at this call or in one copy of the shared body. Nested shared functions have their own counts. A branch can skip a site and a loop can execute it repeatedly.

Hover also identifies known `Utility.Wait`, `Utility.WaitMenuMode` and `Utility.WaitGameTime` calls, including calls reached through Reed helpers. The first timer pauses in menu mode, the second keeps running, and the third counts game hours. Shared fields and properties can change while execution is suspended. A local preserves a captured value but cannot freeze a referenced object. Other calls can also permit reentry. See [Papyrus execution](papyrus/runtime.md#native-delayed-and-latent-behavior).

When a body reads the same typed form at several sites, hover shows the number of sites. Store a result in a `let` only if all uses should observe the same lookup.

## Tools and artifacts

The [VS Code extension](../editors/vscode/README.md) uses the same project selection as the CLI. Navigation follows the file containing the declaration, including an `impl`. `folio fmt` checks formatting in both languages. The existing Papyrus lint rule applies only to Papyrus.

The PEX header names the primary file. A function with instructions from other files can lose its PEX line map. Folio retains source locations for its own diagnostics. Use `--project` with the [PEX tools](architecture/tooling.md#pex-tools) for the exported Papyrus surface. Single-member patch input and standalone declaration generation still use Papyrus. Rebuild the project to change a Reed source.

See the [compiler pipeline](architecture/compiler.md) for binding and expansion rules, and [builds and artifacts](architecture/build-artifacts.md) for ownership, caching and publication.
