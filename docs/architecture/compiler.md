# Compiler pipeline

Folio receives consistent project inputs containing file identities, source text, source language, visible declarations, target, and settings. The frontend does not read the filesystem or manifest. Semantic queries return structured facts and diagnostics. The backend consumes analyzed and validated low-level representations.

## Syntax and semantic analysis

The [analysis host](../../modules/compiler/analysis/src/lib.rs) stores `SourceLanguage` alongside each file revision. The two frontends parse independent grammars. Both preserve trivia, errors and byte ranges for queries and formatting. Configuration and source selection stay in the [project model](project-model.md#experimental-reed-sources).

The [Reed frontend](../../modules/languages/reed/src/lib.rs) exposes a lossless Rowan tree and a [typed syntax model](../../modules/languages/reed/src/ast.rs) for script, implementation and module fragments. Newlines carry no statement semantics. The [language guide](../reed.md) describes access, expressions and the experimental compatibility policy.

The Papyrus frontend combines a handwritten scanner, recursive descent parsing, and Pratt expression parsing. Its Rowan CST preserves tokens, whitespace, comments, and error ranges. AST access allows required nodes to be absent while a document is being edited. Continuations may have trailing comments; casts parse a type suffix at the documented precedence. Header, documentation placement, reserved-name, modifier, and declaration-shape checks retain the source locations needed by diagnostics.

The Papyrus parser limits the combined nesting of control statements and expression operators to 128 levels.
The [parser](../../modules/languages/papyrus/src/parser/expressions.rs) tracks both recursive operands and
the tree height of left-associated and postfix chains. Parallel arguments, same-level branches and consecutive
statements share no cumulative cost. Excess input is retained in an error node up to the next enclosing delimiter,
logical line or declaration boundary. This resource limit protects recursive visitors and is local to Folio.

### Owners, signatures and bodies

A [view-local owner](../../modules/compiler/hir/src/lib.rs) identifies a script's primary declaration or a module by file and ordinal. A `DefId` selects a member within that owner. A source span always includes the actual file, even when the member belongs to a different file's script. These identifiers never enter the artifact cache.

The [analysis view](../../modules/compiler/analysis/src/lib.rs) finds an owner by file and offset with `script_at`, enumerates a physical file's owners with `owners_in_file`, and resolves signatures and bodies with `definition_id`, `member` and `body`. A file-wide `hir` query requires an unambiguous owner. Builds select the final script by name. An `impl` requires an exact match to a Reed primary in the root project.

Declaration summaries are independent of function body contents. [Source and API declarations](../../modules/compiler/analysis/src/semantic/pipeline.rs) distinguish variable, property and callable namespaces. Duplicate definitions are rejected within a namespace. Calls select callables, including the current state implementation, while ordinary reads and writes resolve accessible values. A field or property named `GetState` or `GotoState` remains a value alongside the generated method of the same name. [Symbol keys](../../modules/compiler/hir/src/lib.rs) preserve the owning script, state, accessor and local declaration identity. Papyrus lookup folds ASCII case. Bindings distinguish the current instance, a type qualifier and a parent receiver before control-flow construction. Source spelling and locations remain available for presentation.

The [embedded library](../../modules/compiler/analysis/src/library.rs) supplies read-only Reed sources to views that contain Reed. CK is available by default. The [root manifest](project-model.md#experimental-reed-sources) selects optional SKSE modules. A project declaration takes precedence. The [Reed collector](../../modules/compiler/analysis/src/semantic/reed.rs) registers owners before attaching implementations. The [library binder](../../modules/compiler/analysis/src/semantic/reed/bind/library.rs) checks built-in member bodies against the selected SDK and follows resolved calls to propagate missing requirements to dependent helpers. Unavailable functions carry the reason to a user's import or call. Other members remain usable. Shared source dependencies use the consumer's normal module checks.

[Signature collection](../../modules/compiler/analysis/src/semantic/reed/signatures.rs) prepares per-fragment imports, folds constants and collects parent contracts before children and default implementations before states. [Function collection](../../modules/compiler/analysis/src/semantic/reed/signatures/functions.rs) exports native entries automatically. Implementations that omit event parameter types use the contract's runtime parameter list and bind local names by position. The [export projection](../../modules/compiler/analysis/src/semantic/reed/exports.rs) supplies the Papyrus view of each declaration, including separate getter and setter permissions. The Reed view uses exact names. Private and `pub` members normally receive generated runtime names. Overrides retain inherited dispatch names. Exports, `@editor` properties and [`@unmangled` fields](../reed.md#preserving-field-names) keep their source spelling. The field symbol carries that spelling through declaration, reads and writes while access stays private. Conflicts are checked in the corresponding Skyrim namespaces.

[Reed lookup](../../modules/compiler/analysis/src/semantic/reed/lookup.rs) resolves a value in the current owner and its ancestors before considering imports. A visible value can shadow a script or module qualifier even before its initializer has been evaluated. [Constant folding](../../modules/compiler/analysis/src/semantic/reed/constants.rs) records pending references by declaring owner and original name. Resolving a constant schedules just the expressions whose remaining inputs are ready.

The [Reed body checker](../../modules/compiler/analysis/src/semantic/reed/bind.rs) checks calls and exits after [private return inference](../../modules/compiler/analysis/src/semantic/reed/bind/inference.rs). A pending expression is revisited when a referenced function acquires a result type. A cycle without a determinable result needs an explicit annotation. Parameters and initialized locals carry separate presence and initialization facts. [Conditional binding](../../modules/compiler/analysis/src/semantic/reed/bind/control.rs) tracks true and false paths independently, saves nullable receivers once and invalidates proofs on assignment. Blocks with a tail yield its value. A required operand that leaves the function makes the expression diverge. Short-circuit operands, optional calls and loop bodies can be skipped.

The [Papyrus reuse decision](../../modules/compiler/analysis/src/semantic/reuse.rs) runs after script selection and signature collection. It compares declaration locations as well as types, defaults, flags and state contracts. A successful unchanged caller can retain its HIR when its ancestors, imports and referenced declarations are unchanged. The first relevant signature comparison records the caller's lookup dependencies, including imports and ancestors. Later comparisons reuse that set for the lifetime of the unchanged binding. Changed project policy, membership or inheritance can invalidate the whole set. Only pending files expand inheritance, check contracts and bind bodies. Descendants share each source ancestor's immutable member list. External declarations retain the location of the consuming script's parent reference.

Each [HIR body](../../modules/compiler/hir/src/body.rs) refers to a single member signature. Statements and expressions have body-local IDs. Queries, lint and lowering visit the same expression nodes, including implicit conversions. Resolved places distinguish frame storage, script fields, Auto backing storage, accessor calls and array elements. A call records its dispatch, receiver, argument labels, source order, parameter positions and applied defaults. An unresolved argument retains its position without shifting the bindings of later arguments.

Papyrus body analysis uses one semantic `Scope` with lexical binding frames. Names leave visibility when their block ends; independent sibling blocks can declare equally named locals. Each local symbol includes its declaration identity, so distinct bindings receive distinct MIR storage even when their source spelling matches. Storage allocation remains function-wide, and an uninitialized loop-local declaration does not insert a reset on every iteration. The implementation is divided between parameter and statement checking in `semantic/scope.rs`, and child modules for expression analysis, name and member resolution, and call checking. These phases share HIR facts, diagnostics, and cancellation state; module boundaries do not introduce separate analysis passes.

Salsa manages analysis inputs and queries. The host validates and applies file additions, replacements, and removals in batches, keeping text, revision, CST, and semantic facts consistent within a query view. Papyrus analysis and PSC extraction both use the [located declarations](../../modules/languages/papyrus/src/lib.rs) for header checks. Unchanged source text and dialect reuse parsing and located declarations. For Reed files, [project projection](../../modules/project/build/src/lib.rs) passes the text and tree used by provider selection as one immutable input. Raw text supplied directly to analysis is parsed on demand. A separate position-free list is materialized only on request. Unchanged host inputs reuse the same immutable view and completed semantic facts. Removal releases the host's text and derived syntax, and makes the input slot reusable. Removing the last source retires the database. Revision history survives removal, and older views continue to own their immutable results.

External declarations, user flags, and argument filling policy invalidate the view only when their contents change. Existing views retain their original results. Inputs that affect semantics, including targets, visible APIs, and language policy, contribute to query identity. Salsa's internal keys do not cross CLI, LSP, or disk cache boundaries.

Completed HIR scripts are shared through immutable `Arc` values. Semantic initialization allows one computation per view; cancelled owners release it for retry, and waiting readers can cancel independently. [External declarations](../../modules/compiler/analysis/src/semantic/external.rs) own the shared, case-normalized SDK index. The [script table](../../modules/compiler/analysis/src/semantic.rs) looks up source definitions first and reads external entries in place. Unchanged declarations with the same profile retain their signatures and literal checks across API edits. External validation also depends on the selected source names and on the signatures of source ancestors inherited by external scripts. Its cache retains one completed result for that environment. [Cross-revision reuse](../../modules/compiler/analysis/src/semantic/reuse.rs) retains one preceding completed analysis. Unedited, valid files reuse their declarations. A body-only edit with unchanged public facts and locations preserves other scripts' HIR. Changed signatures, flags or definition spans invalidate affected users, including inherited and imported names. Changes to selected root identities, inheritance or analysis policy invalidate body reuse across the view. Failed files are checked again. Cancelled computations cannot seed a later view.

[Reed body reuse](../../modules/compiler/analysis/src/semantic/reed/incremental.rs) compares the source slice, extent, owner, signature, fragment imports and referenced declaration sets including ancestors. Functions in one fragment share the comparison of its owner, imports and their ancestry. Dependencies include missing ancestors whose later appearance can redirect a lookup. A change to inferred result types invalidates earlier comparisons before the final binding pass. A body containing an error expression cannot enter the cache, even when the diagnostic belongs to another declaration. Private results are separate from declared signatures. An owner can reuse its inferred types when every inferred body across its fragments still qualifies. Otherwise inference starts without previous results, then checks for type changes before reusing callers. Cached bodies precede [module attachment](../../modules/compiler/analysis/src/semantic/reed/modules.rs). A module implementation change therefore regenerates the helper code for consumers even when their own syntax and call bindings still qualify for reuse.

External APIs use the shared declaration model. Root sources retain their function bodies separately. Required parameters, known literals and unavailable defaults remain distinct through HIR and signature help. The [shared constant model](../../modules/foundation/profiles/src/constants.rs) decodes individual literal values. The [Papyrus adapter](../../modules/languages/papyrus/src/literals.rs) consumes existing CST tokens for expressions, initializers and defaults. External literal strings pass through Papyrus tokenization first. [Reed constants](../../modules/compiler/analysis/src/semantic/reed/constants.rs) resolve names in the declaring scope and retain the type of a folded reference. HIR expressions, omitted arguments, read-only getters and inlined reads share the decoded constants. Lowering requests signed-magnitude interpretation for a direct negative operand without tokenizing the literal again. MIR references the same decoded string data. A PEX-derived callable of unknown kind remains unclassified. Overriding it requires a declaration that identifies the kind.

Contextual conversions are recorded in HIR for assignments, returns, arguments, and applicable operators. Explicit object casts require a shared ancestry chain. `Parent` has a restricted receiver identity rather than an ordinary object-value binding; legal inherited calls retain `CALLPARENT`. Integer values share a decoder across initializers, defaults, expressions, array lengths, and language help, including full-width 32-bit hexadecimal bit patterns and the decimal signed minimum. Unsigned hex spelling is interpreted as signed two's-complement bits (`0x80000000` is -2147483648, `0xFFFFFFFF` is -1), including before Int-to-Float widening. Decimal literals remain range checked. Explicitly minus-prefixed literals retain signed-magnitude limits; invalid direct signed literals cannot fall back to runtime negation of a separately decoded operand.

An assignment must resolve to actual storage. Full property accessors retain
their own signatures and native flags. A compound update requires both read
and write access. Calls select a callable independently of a same-named
external property. A call result cannot be invoked as another function.
Skyrim state entry and exit handlers are parameterless instance events in
both the empty state and named states. For external instance overrides the checker compares dispatch signatures, including return and ordered parameter types. A void function and an event can share this signature. The checker still validates lifecycle callbacks, and newly compiled overrides require a known, matching declaration kind. An intermediate PEX declaration with unknown callable kind cannot hide a known ancestor contract from a named state.

## Diagnostics and generation gates

Analysis preserves usable local HIR and diagnostics after errors so hover, definition queries, and lint can still work. Diagnostics contain stable codes, severity, file locations, and related locations where needed. Terminal and LSP adapters handle presentation.

Analysis checks declaration default values independently of call sites, property access permissions and forms, inherited property conflicts, and named-state callable contracts. Defaults belong to individual parameter positions and may precede required parameters. Named calls can omit those defaulted positions; omitted required positions still follow the configured argument-filling policy. Shared pure declaration validators also check API header facts without compiling dependency function bodies. Generation strictly checks unresolved symbols, error types, and target constraints. The ability to provide editor facts for part of a file does not make that file valid for a build.

The [state checker](../../modules/compiler/analysis/src/semantic/reed/bind/states.rs) follows the declaring script through immutable aliases and checks the receiver of `GotoState` and comparisons with `GetState`. The [ModEvent checker](../../modules/compiler/analysis/src/semantic/reed/bind/events.rs) recognizes the native registration and removal signatures. It checks qualified callback ownership and checks module event payloads against exported instance events. Both checks retain the game's string arguments.

## Shared control flow

[Named values](../../modules/compiler/analysis/src/semantic/reed/named.rs) enter the owner namespace without creating storage. Enums are available before constant folding. Their owner and source name determine identity. A closed enum cannot receive an arbitrary external integer or default to a missing zero value. The [body checker](../../modules/compiler/analysis/src/semantic/reed/bind/named.rs) folds constant masks and resolves dynamic masks against the selected SKSE Math declarations when enabled. A form read emits a checked global lookup and, for a derived type, a nullable cast. Changed enum values, form sources and generated global call targets participate in body reuse checks. The [MIR builder](../../modules/compiler/mir/src/build/expression.rs) erases conversions between masks or enums and their underlying integer representation.

Membership uses the array `Find` intrinsic, the selected `FormList.HasForm` instance method, an all-bits comparison or two integer comparisons. The binder saves the left operand before evaluating the collection or lower bound. Range tests use short-circuit comparisons so a value below the lower bound skips the upper bound for both `in` and `!in`. Only the path inside the range can rely on writes made by the upper bound.

[Compound updates](../../modules/compiler/analysis/src/semantic/reed/bind/statements.rs) for flags and `??=` capture the receiver or array and index before reading the current value. For `??=` the read supplies the condition of an ordinary HIR branch. The fallback and store belong to its absent arm. The continuing paths merge definite assignment and presence facts.

[Safe indexing](../../modules/compiler/analysis/src/semantic/reed/bind/control.rs) captures the array, then captures the index only on the present path. A short-circuit bounds test dominates the slot read. The missing-array path and failed bounds checks join before a scalar default. A reference result can also need the default after a successful read of an empty slot.

[Match binding](../../modules/compiler/analysis/src/semantic/reed/bind/matching.rs) stores the subject in one frame local. Tests compare that local against constants and frame values in source order. Alternatives short-circuit and assign each shared binding by name. A guard runs once with the selected captures. Its false edge continues to the next arm, so guarded arms make no contribution to exhaustiveness. A guard that changes the subject variable or a compared value invalidates facts about that value. Coverage must be complete before the final arm can be unconditional. Only continuing arms contribute to the common result type and definite assignment facts. Branches use the same conditional HIR and cleanup scopes as ordinary blocks.

[Pattern binding](../../modules/compiler/analysis/src/semantic/reed/bind/patterns.rs) saves the initializer before testing presence or length. A nullable array short-circuits before the length read. After the bounds test, constant tests, comparisons with existing frame values and captures read slots in source order and `_` skips a slot. A suffix shares the length used by the test. Captures before a later constraint use a temporary until all constraints succeed. Conditional bindings live in their success block or match arm, while declarations with an exiting `else` remain visible on the continuing path.

A `guard` combines Boolean tests and bindings using the same ordered tests as `let … else` and `if let`. Each success passes its captures and presence facts to the next clause. The tests share a single failure branch with the outer names and the intersection of facts from every possible mismatch. Earlier captures remain visible to the success branch even when the failure block intervenes in the source.

[Deferred blocks](../../modules/compiler/analysis/src/semantic/reed/bind/defer.rs) bind once in their declaration environment. A deferred read cannot rely on a mutable local still being present. Delayed assignments affect flow facts on scope exit, including a loop's `break` edges. [MIR construction](../../modules/compiler/mir/src/build/statement.rs) records reached cleanups by lexical depth, captures the exit value before any cleanup can overwrite it, then emits the affected blocks in reverse order. A loop transfer stops at the loop's entry depth. Each copy preserves its source locations and has separate local storage.

The [Reed binder](../../modules/compiler/analysis/src/semantic/reed/bind/calls.rs) resolves `nameof` in the instance callback namespace and `stateof` in the selected script's state namespace, including Papyrus source and API dependencies. It records the referenced declaration for editor queries and emits the runtime spelling as a string literal. Neither operation requires a runtime helper. State declarations participate in body reuse checks even when a state has no methods. A semicolon on a non-native procedure or event creates an empty executable block that retains dispatch identity.

[Extension imports](../reed.md#extension-imports) have a separate per-fragment namespace. [Lookup](../../modules/compiler/analysis/src/semantic/reed/lookup.rs) filters candidates by receiver type after instance methods and intrinsics. The [call binder](../../modules/compiler/analysis/src/semantic/reed/bind/calls.rs) keeps the written member access for navigation and places the receiver in argument slot zero. Global dispatch, argument evaluation, safe access and module expansion use the same rules as ordinary calls.

The binder resolves `.name` as a named slot and a separate value read in the caller. The dot carries the label span so the two references remain independently navigable. [Built-in type families](../../modules/compiler/analysis/src/semantic/reed/specialize.rs) select a concrete signature for `Numbers` and `Arrays` from argument slot zero. Each checked body retains the signatures it needs for incremental reuse. The [library binder](../../modules/compiler/analysis/src/semantic/reed/bind/library.rs) checks each requested body with concrete parameter and result types before module expansion. The original definition remains the source for navigation.

[Reed iteration](../../modules/compiler/analysis/src/semantic/reed/bind/loops.rs) saves the source and bounds in frame locals and constructs a typed HIR loop. Forward traversal binds the visible values before incrementing the cursor. Reverse traversal of a half-open range decrements the upper bound before binding. A closed range in either direction binds first and records whether another value remains before stepping. This avoids arithmetic past either integer limit. All paths advance before entering user code, so a `continue` can always jump to the condition. With `for let` the loop reads the slot once and tests the saved value before entering the body. Empty slots still advance the cursor. The binder intersects the normal exit facts with each `break` path. MIR restores the enclosing loop's targets after each nested body.

[Reed literal binding](../../modules/compiler/analysis/src/semantic/reed/bind/literals.rs) reuses array allocation and ordered element stores. An expected array type supplies the slot type when available. Interpolation binds each expression and builds a balanced tree of string additions with explicit conversions. This bounds recursion for long messages and keeps evaluation in source order.

[Shared MIR](../../modules/compiler/mir/src/lib.rs) builds a graph for each non-native callable in a checked script.
Both languages use the same [expression](../../modules/compiler/mir/src/build/expression.rs)
and [statement](../../modules/compiler/mir/src/build/statement.rs) rules.
Block zero is the entry. Statements, expression tails, loops and short-circuit operators share
conditional edges and joins. Each continuing arm of an expression-valued `if` writes its result
to a common local. A returning arm contributes no value to the join.
The graph keeps symbolic fields, frame identities, typed operands and resolved call dispatch.
A Reed nullable receiver or narrowing to a non-null reference requires an explicit HIR
`AssumeSome` proof before the target can erase nullability. Papyrus keeps its own conversion rules.

After an unconditional transfer, disconnected blocks retain the remaining source for target diagnostics.
Lowering checks those operations separately and discards their instructions, frame slots and target decisions.
Cancellation abandons the script without publishing a partial graph.

### Inline calls and module helpers

The [expander](../../modules/compiler/mir/src/expand.rs) uses statically selected functions on the current
script. It recognizes the script's own globals and eligible calls on `Self`. Calls on other instances,
parent dispatch and state overrides keep their runtime semantics. The [graph splice](../../modules/compiler/mir/src/expand/splice.rs)
gives each expansion fresh locals, captures evaluated arguments once, restores default-initialized locals
on every invocation and redirects returns to the caller's continuation. Operations keep their source
locations and a chain of inline call sites.

Explicit `inline` calls expand first. A cycle of mandatory expansions is an error.
For an ordinary module helper the compiler estimates the size of its expanded body across **all** call sites.
Up to 64 graph items in total qualify for expansion. The estimate includes blocks, operations, locals
and the work needed to capture arguments and handle returns. This keeps small helpers inexpensive even
when a script calls them repeatedly. Recursive or larger helpers can share a global body in the calling
script. A separate budget of 65,535 added graph items per script bounds growth through nested calls.
Exceeding that budget keeps optional calls and rejects mandatory expansion. These are compiler choices
independent of the VM table limits. Ordinary script functions survive expansion. Module helpers survive
only if a reachable call from a script member still needs them, directly or through another helper.

The MIR program records the [decision](../../modules/compiler/mir/src/lib.rs) for each candidate in that consumer. The [Reed hover query](../../modules/tooling/ide/src/reed/execution.rs) uses the same expander, associates call sites with their original source spans and retains a compact report per script. The query counts external global call sites in reachable expansion blocks or in one copy of a retained helper body, including inlined children. It does not multiply counts by callers or follow calls into other shared bodies. The [wait analysis](../../modules/tooling/ide/src/reed/execution/waits.rs) propagates known native Utility clocks through bound Reed calls. The [flow analysis](../../modules/tooling/ide/src/reed/execution/flow.rs) follows branches and loops backwards to identify categories of shared storage reachable after those calls. These are informational observations. The compiler makes no scheduling or synchronization guarantee.

## Target lowering and Skyrim IR

The current generation target is the Skyrim SE Papyrus ABI. After type and context checks, each feature use is implemented directly, lowered equivalently, or rejected. Visible APIs, runtime requirements, target instruction capabilities, and build settings remain separate concerns.

The [target profile](../../modules/foundation/profiles/src/lib.rs) selects an ABI and its table limits.
The [capability rules](../../modules/foundation/profiles/src/capabilities.rs) select a representation for
each target-sensitive feature. A successful decision carries the feature, implementation and source span.
Binary and compound operators retain the exact token for target rejections. A rejection stops generation
for this script. SDK declarations cannot add instructions or change these choices.

| Skyrim SE operation | Representation | Basis |
| --- | --- | --- |
| Mutable Auto property, parent call | Auto backing field, direct parent dispatch | [Property and dispatch contracts](../papyrus/runtime.md) |
| Array creation, length and search | Direct operations with a literal creation bound | [Array rules](../papyrus.md) and [VM capacities](../papyrus/runtime.md#runtime-capacities) |
| Integer remainder | Direct integer opcode | [Operator rules](../papyrus.md) |
| State methods and AutoReadOnly | Generated state callbacks and constant getter | [Runtime and saved storage](../papyrus/runtime.md) |
| Implicit conversion and unary plus | Explicit cast and identity | [Language rules and Folio policy](../papyrus.md) |
| Short-circuit Boolean and compound assignment | Conditional edges and a single read, computation and write | [Evaluation order](#evaluation-order) |
| Float remainder, including `%=` | Rejected at the operator | [Unspecified Float remainder](../papyrus.md) and no corresponding Skyrim opcode |

The [backend](../../modules/backends/pex/src/lib.rs) maps the ABI to a layout in the independent
[codec](../../modules/formats/pex/src/lib.rs). The build plan and header use that layout's write version.
Reading a version does not select it for generation.
The source bound on array creation is independent of the size of an array returned by a runtime API.
The [language reference](../papyrus.md) and [dialect reference](../papyrus/dialects.md) describe the source rules.

The [shared project check](../../modules/project/build/src/check.rs) runs the same cancellable
[lowering](../../modules/compiler/lowering/src/lib.rs) for CLI checks, builds and editor diagnostics.
The [function lowerer](../../modules/compiler/lowering/src/function.rs) allocates physical slots and
[selects operations](../../modules/compiler/lowering/src/function/operation.rs) for reachable blocks.
Each script goes through [Skyrim IR validation](../../modules/compiler/skyrim-ir/src/validation.rs)
after argument filling, backing field creation and temporary allocation. A successful result is a read-only `ValidatedScript`.
The build retains it through PEX emission. A standalone, editable `Script` must pass validation at the backend boundary.
[Skyrim VM capacities](../papyrus/runtime.md#runtime-capacities)
apply to the resulting tables, including accessor frames and the two [generated state methods](../../modules/compiler/skyrim-ir/src/skyrim.rs).
The [roadmap](../planning/roadmap.md#papyrus-conformance) tracks open questions about inherited limits.

[Skyrim IR](../../modules/compiler/skyrim-ir/src/lib.rs) keeps a slot identity for each operand and write destination.
Parameters, locals, fields, inherited fields, `Self` and the state slot remain distinct until PEX encoding.
Inherited slots retain their declaring owner. A child never emits its parent's storage.
A frame name that would hide a field is renamed during allocation, preserving the field name used in saved objects.
Validation checks slot bounds, visibility, types, calls, property access, generated methods and native declarations.
It checks each block's instructions, branch conditions, return values and successor IDs, including blocks outside the entry path.

Mutable Auto properties use generated backing variables. A Reed `private set;` restricts source writes while preserving this storage. `@editor` controls editor visibility independently of source permissions. Initialized AutoReadOnly properties use literal-returning Skyrim IR getters and have no backing variable in the emitted object. `Hidden` metadata applies to script/property entries; `Conditional` applies to script/variable entries and reaches mutable Auto backing storage. Configured `UserFlag` definitions retain a resolved bit and declaration scopes, so Property and Variable metadata is routed separately. A read-only property can retain Property-applicable metadata; storage-only flags are rejected because it has no variable. Conditional AutoReadOnly is conservatively rejected while its reference evidence remains unresolved.

## Evaluation order

[Call lowering](../../modules/compiler/mir/src/build/call.rs) and expression evaluation preserve source order. The [MIR builder](../../modules/compiler/mir/src/build/call.rs) computes side effects on demand once per expression in the current body. Each use still emits its own evaluation.

- `&&` and `||` use conditional jumps, so an unselected branch is not evaluated.
- Arguments are evaluated in source order, then passed in their bound parameter positions. A field slot is captured before a later argument can invoke code or an accessor. A local or parameter value is captured before a later block can reassign it.
- Compound assignment evaluates its receiver, array, and index once, preserving the required old value before evaluating the right side.
- A binary expression captures its left result before evaluating a right side that could overwrite the underlying storage.
- Implicit Boolean and string conversions become explicit MIR operations attributed to the original expression. A field read through `Self` receives the same contextual conversion as an unqualified read. A difference in type name casing alone requires no cast.

These evaluation rules do not make a compound assignment atomic. External property access or another operation that releases an engine instance lock can allow interleaved execution, even when each receiver is evaluated once. See [Engine semantics](../papyrus/runtime.md) for scheduling and reentrancy boundaries.

Skyrim calls require a destination even for a function without a return value. [Lowering](../../modules/compiler/lowering/src/function.rs) allocates one write-only destination on the first such call in a function and reuses it for subsequent calls. No expression can read this slot.

State methods and array operations are generated as target operations. `GetState` reads the state slot; `GotoState(asNewState)` emits OnEndState, state assignment, OnBeginState, and an explicit void return in that order. Named Find/RFind arguments come from the shared intrinsic signatures. Ordinary native APIs still require visible declarations. The [Papyrus language reference](../papyrus.md) distinguishes reference rules, reference-compiler defects, Folio behavior, and unresolved conformance questions. In particular, reproducing a historical compiler defect is not itself a requirement for equivalent lowering.

## PEX generation and optimization

Papyrus analysis uses the [shared documentation extractor](../../modules/languages/papyrus/src/documentation.rs) for script, property, function and event declarations. HIR and Skyrim IR share each script's local member documentation by source span and namespace. Explicit accessors keep their own documentation. An `AutoReadOnly` getter shares its property's span but has no callable documentation. Generated state methods keep their built-in descriptions. PEX output uses empty strings for undocumented declarations independently of debug line settings. The build key includes the source text, while documentation on external declarations stays outside the dependency signature.

The [PEX backend](../../modules/backends/pex/src/lib.rs) accepts validated Skyrim IR or validates a standalone script and maps typed slots to identifiers. It consumes bound calls and generated methods directly. The [instruction encoder](../../modules/backends/pex/src/instructions.rs) omits jumps to the next block. A conditional edge may require one or two instructions. It patches relative offsets using the actual instruction positions after every block start is known. Debug line entries follow emitted instructions. The Skyrim debug format has one source file per script.
If a function declaration or emitted operation comes from another file, including an inlined helper,
the backend omits the entire line table for that function. Other functions retain their mappings. The independent [PEX codec](../../modules/formats/pex/src/lib.rs) rejects unsupported game IDs, versions, and opcodes. It checks accessor type names by their case-insensitive spelling across string table entries. [External inspection](build-artifacts.md#external-pex) can read structurally valid files even when their counts exceed a packed VM field.

A trailing void `RETURN` is added only when MIR control flow can still reach the end of the function. Expansion decisions and evaluation order are independent of debug line mappings.

[Builds and artifacts](build-artifacts.md) defines PEX byte caching and output publication.

## Compiling a single member

[`folio pex patch`](../../modules/apps/cli/src/pex/patch.rs) accepts one member declaration or a complete PSC through `--source`. A fragment exported by `pex decompile --member` contains comments identifying the original PEX by BLAKE3 digest and the selected member by name. Keep these lines with the fragment. `--expect` can supply an independent original digest. A mismatch or ambiguous selection stops the operation.

The [member compiler](../../modules/project/build/src/patch.rs) takes the surrounding declarations, storage and callable signature from the original object. Project inputs supply external declarations. [Semantic analysis](../../modules/compiler/analysis/src/semantic/member.rs) binds the selected body, with diagnostics mapped to the supplied text. A patch that uses a conflicting Papyrus or Reed declaration reports both declarations at the use site. Errors in unrelated bodies do not block the patch. Parameters bind by position and must keep their types. A source alias names its positional slot locally. The original PEX retains its parameter names. The return type and dispatch mode must match, and the target must have a replaceable implementation. A native declaration has no such body.

[Member lowering](../../modules/compiler/lowering/src/member.rs) builds the selected body's shared control flow
in isolation. It uses the same target operation selection and existing field, backing-variable and parameter slots.
[Member validation](../../modules/compiler/skyrim-ir/src/validation.rs) checks the replacement in that layout.
The backend consumes the validated member and replaces the locals and instructions, appending any new strings. Other bodies need no source representation. The compiler clears an obsolete, uniquely associated debug line map with a warning. Duplicate associations are an error. A same-named record in another state stays with its original state.

Before saving, the CLI reads the encoded result again and [checks the changes](../../modules/tooling/pex/src/diff.rs) against the original, including the other bodies, signatures, debug data and storage. It rechecks the project, PEX and PSC inputs. The result is a [separate loose artifact](build-artifacts.md#output-ownership-and-recovery). Interface or storage changes require a full project build.
