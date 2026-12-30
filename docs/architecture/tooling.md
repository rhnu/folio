# Tools and editor services

CLI and LSP use the same project resolution and analysis view. Tooling uses the compiler’s name resolution and type rules. Libraries return structured results. Process entry points handle logging, output formats and protocol messages.

The [shared project check](../../modules/project/build/src/check.rs) combines
semantic diagnostics and target feasibility. The CLI and language server use
the same limits and source locations. Only a build retains the validated Skyrim IR
for PEX generation. Formatting and declaration extraction use the source
dialect independently of target generation.

Completion, declaration navigation, references and rename share the compiler's namespace-aware symbol keys. Signature help and parameter hints consume bound argument positions and labels from HIR. A recovered argument with no bound position does not consume another argument's parameter. An unavailable PEX default is displayed as `= ?`.

## CLI and machine output

The CLI keeps command arguments and error classification in `main.rs`. Internal modules separate command coordination (`commands.rs`), text and JSON reports (`reporting.rs`), and project creation (`scaffold.rs`). They use the same shared project services and process logging boundary.

`folio` accepts global `--manifest-path`, `--log-filter`, and `--log-format` options. Commands include `init`, `new`, `metadata`, `tree`, `check`, `build`, `fmt`, `lint`, `verify`, `pex`, `lsp`, and `declarations`. Consult `folio --help` and each subcommand's help for its arguments.

`metadata` defaults to JSON. `tree`, `check`, `build`, `lint`, `verify`, and `pex` default to text and can select JSON. Project metadata, dependency trees, and build results have versioned schemas. Stdout carries the requested data and stderr carries logs. For `folio lsp`, stdout carries LSP messages only.

Exit status is 0 on success, 2 for project or source errors, and 1 for I/O or process errors.

In a [mixed project](project-model.md#experimental-reed-sources), `check` and `build` include both languages. `metadata` and `tree` identify each selected script, including multiple scripts from one file. `fmt` and `fmt --write` select the formatter for each source language. `lint` applies Papyrus rules only to `.psc` sources. `declarations generate` reads PSC directories.

## PEX tools

The [PEX CLI](../../modules/apps/cli/src/pex.rs) accepts standalone artifacts. Project verification uses `folio verify` and the [last successful build](build-artifacts.md#output-ownership-and-recovery). Only `pex patch` requires project resolution. Other PEX commands that accept declaration evidence load a project on request.

### Inputs and selection

[Discovery](../../modules/tooling/pex/src/input.rs) retains each input's position, physical path, and any archive member path and zero-based ordinal. A directory is searched recursively. [BSA input](../../modules/tooling/pex/src/input/bsa.rs) supports Skyrim v104 and v105, including zlib and LZ4 compression. The index is read first. Each selected entry is decoded on demand with limits on both declared and actual output. The size limits are 64 MiB per PEX and 256 MiB per assembly listing.

Use `--entry scripts/Quest.pex` to select an archive member, including a hash lookup when names are unavailable. Use `--entry-index` to distinguish duplicate entries. Unidentified entries are reported. Folio preserves every source and makes no assumptions about game or mod-manager precedence.

`--object` selects the declared script. A bare `--member OnUpdate` can match several states. Use `.OnUpdate` for the empty state, `Scene.OnUpdate` for a named state, or `Health.Get` and `Health.Set` for accessors. A single-member export or patch requires a unique match. For a query or dump, `--state` can restrict functions to one state.

### Reading and comparing

- `info` gives the file identity, versions, header, objects and diagnostics. [`dump`](../../modules/tooling/pex/src/view.rs) expands declarations, locals, operands, jump targets, byte offsets and trustworthy debug lines. Add `--tables` to keep file-wide tables when selecting a member.
- [`find`](../../modules/tooling/pex/src/query.rs) takes one of `--text`, `--script`, `--state-name`, `--member-name`, `--opcode`, `--string`, `--constant`, `--property` or `--call`.
- `refs` follows calls, reads, writes, event names and form references. Filter by `--kind`, `--name`, `--plugin` or `--form-id`. A form ID accepts decimal and hexadecimal spelling. The evidence distinguishes literals, values inferred from earlier instructions and values known only at runtime.
- `deps` reports parents, types and external calls. `check` adds structural and control-flow diagnostics. A unique ancestor declaration can supply the type of an inherited field or the `::Name_var` storage of a mutable Auto property. The report identifies inferred receivers. Frame and object slots take priority. State methods and optional state callbacks check arguments and return slots even without SDK declarations. Signature checks use the inspected object's own parent. Missing, ambiguous or cyclic ancestry that prevents verification of an argument or return type makes the call `unknown` and counts toward `unverified`. A proven mismatch takes precedence. A missing declaration, multiple candidates and a mismatched signature are separate outcomes.
- [`diff`](../../modules/tooling/pex/src/diff.rs) compares explicit files even after a rename. For collections it pairs filenames ignoring ASCII case and reports duplicate candidates. Narrow an archive with `--left-entry`, `--left-index`, `--right-entry` or `--right-index`. The report separates byte identity, layout, metadata, declarations, storage and code. `--source` adds recovered text for changed bodies when possible. Differences alone are a successful result.

`deps`, `check`, `decompile` and `diff` accept repeated `--resolve` arguments for PSC files, declaration bundles, PEX files, PEX directories and BSAs. `--project` or an explicit `--manifest-path` adds the [selected project declarations](../../modules/apps/cli/src/pex/catalog.rs). When declarations compete, source recovery warns and ignores the ambiguous provider. A catalog that fails to load cannot establish a missing dependency or a unique declaration. Queries and comparisons still report the available bytecode. Source export stops before writing files if a requested catalog fails.

Use `--project` for Reed sources. Project analysis combines each primary with its `impl` fragments before supplying its Papyrus exports to the PEX tools. A standalone `.reed` file is insufficient for `--resolve`. The [single-member patch command](../../modules/apps/cli/src/pex/patch.rs) accepts Papyrus source and can call the selected Reed exports. Compile a replacement written in Reed with `folio build`.

### Editing and recovery

[`disasm` and `asm`](../../modules/tooling/pex/src/assembly.rs) share the instruction set and branch labels. The default UTF-8 `.fpas` format carries a separate representation of string indices, raw values, debug records and [binary layout](build-artifacts.md#external-pex). Edit an instruction or label in place. Reassembly needs only the listing. A table entry can have many users, so change the operand for an edit that should affect only one use.

```powershell
folio pex disasm Quest.pex -o Quest.fpas
folio pex asm Quest.fpas -o Edited.pex
folio pex normalize Edited.pex -o Compact.pex
folio pex disasm Quest.pex --syntax ck -o Quest.pas
folio pex asm Quest.pas -o Rebuilt.pex
```

The CK dialect targets PapyrusAssembler. It can lose original string indices, header details and debug data. Export reports losses and fails if an operand cannot be represented safely. Reassembling a third-party listing preserves the values actually printed in that listing. Extra precision lost to decimal rounding cannot be recovered from text. `asm` infers the dialect from the extension unless `--syntax` is given.

[`decompile`](../../modules/tooling/pex/src/decompile.rs) reconstructs a script or selected member. `--annotate` includes the original instructions. JSON maps recovered lines to instruction ranges. Matching declarations can supply parameter defaults and Event or Function spelling. A declaration with unknown callable kind can still supply defaults. A matching ancestor may establish the kind without replacing the nearer declaration's known defaults or required parameters. Both decompilation and single-member compilation require all identifiable parameter names to match their declared positions before borrowing defaults. A compiler-private slot without a recoverable name uses its ordinal.

A complete recovery can still need declarations, a compatible dependency set and source edits to compile. Unrecoverable bodies retain the original instructions and a diagnostic in a `.psc.partial` reading copy. This includes a property read or write on Self when a same-named field would capture the reference, even with an explicit `Self.` qualifier. With resolved parents, lookup visits fields and properties at each level in order. Inherited fields retain their explicit receiver, and a local holding Self is kept when folding it into a property access could change lookup. Use a project's normal `folio build` for a full script or [`pex patch`](compiler.md#compiling-a-single-member) to replace one body.

### Output and failures

`-o` or `--output` selects a new file or a directory. Batch output retains relative paths and the archive name. The [destination planner](../../modules/apps/cli/src/pex/destination.rs) rejects colliding paths, unsafe member names and existing files. A failed item leaves other independent items available. Without a destination a single disassembly or source export prints the listing to stdout and its diagnostics to stderr.

`--format json` writes one [versioned report](../../modules/apps/cli/src/pex/report.rs) with `schema: 1`, an `items` array and a `summary` containing item, failure and warning counts. Each record identifies its source, optional archive member and output path, diagnostics and any available result. Discovery errors also have records. For `find`, `refs` and `deps`, text output omits sources with neither matches nor diagnostics. JSON retains them. Both formats summarize matches and the number of matching items. Warnings permit success. Incomplete results and invalid content return 2. I/O failures return 1.

## Formatting

`folio fmt` and `folio fmt --check` check root project sources in both languages, list differing files, and return status 2 when formatting differs. Only `folio fmt --write` writes changes.

[Formatter selection](../../modules/tooling/format/src/lib.rs) uses the language of each source. Both formatters operate on lossless syntax without requiring complete dependency APIs or a successful semantic build. Papyrus style uses four-space indentation, basic token spacing, and a final newline. It preserves existing blank lines, each line's existing newline style, comments, string contents, and keyword and identifier spelling.

The [Reed formatter](../../modules/tooling/format/src/reed.rs) uses brace and expression context to indent blocks and space operators. It preserves comments and literal text, formats expressions inside interpolated strings and follows the source's newline convention when inserting breaks. A syntax error in either language stops formatting.

Each candidate is parsed again and checked against the original non-whitespace tokens. The CLI checks all candidates and their original bytes before writing. It preserves the UTF-8 BOM, stages each complete file beside its destination, checks the displaced original and uses a hard link to install only if the destination is still vacant. A conflict stops the batch. If the original cannot be restored safely, the error identifies its recovery path. Earlier successful writes are retained.

CLI replacement gives the formatted path a new file identity. It copies standard file permissions. Other hard links keep their old contents, and platform-specific metadata such as custom ACLs and alternate data streams may be lost. On Unix the file lock is advisory, so a write through an already open handle can still change the displaced original.

LSP document formatting uses the same formatter and rejects stale results if the buffer version or project generation changes.

## Lint

`folio lint` and LSP share Papyrus rules over typed HIR. Reed sources keep their own Boolean and nullable-reference checks. The current rule, `papyrus.prefer-truthy-none-check`, defaults to warning. In `If`, `ElseIf`, and `While` conditions, it suggests replacing `value != None` with `value` when `value` resolves to a script reference. The reversed comparison is also recognized. Parentheses and the logical operators `!`, `&&`, and `||` preserve this boolean context. Other comparisons and explicit casts stop the rule because their operands can require a specific type. Arrays, unresolved types, and other types do not trigger the suggestion.

The rule reports diagnostics without modifying source. Configure its severity as `off`, `info`, `warning`, or `error` under `[lint.rules]`. Warnings do not fail the command; errors return status 2. Disabling lint does not disable compilation diagnostics in `check` or `build`.

## Language server capabilities

`folio lsp` serves project diagnostics, rich hover, completion and resolution, definition and declaration navigation, references, implementations, document highlights, signature help, document and workspace symbols, CodeLens and resolution, parameter-name and Reed inferred-type inlay hints, verified rename, semantic tokens, and whole-document formatting over stdio.

For [Reed sources](../reed.md), the [IDE](../../modules/tooling/ide/src/reed.rs) uses exact source occurrences, file positions and per-declaration imports. Completion respects the current owner and accessor permissions. A module helper copied into several scripts retains one editable declaration. Calls from Papyrus see only the exported surface. Moving an implementation can change navigation without changing the runtime script name or its public signature.

[Reed language help](../../modules/tooling/ide/src/reed/help.rs) uses the lossless token and its syntactic role to select offline descriptions of keywords, annotations, types, literals, operators and delimiters. Examples use Reed code fences. Literal previews share the compiler's value decoding. A pattern's `..` and a range operator have separate explanations. Identifier references retain declaration hover, including names in `nameof` and `stateof`. Keyword completion uses the same descriptions. Reed distinguishes the pattern separator from flag union and the form ID separator from an annotation. Enum members have their own outline, semantic tokens and completion. Form hover retains the plugin, local ID and nullable type. Synthetic SDK calls supply no source-level parameter hints or signature help.

The [stdio loop](../../modules/apps/lsp/src/lib.rs) continues processing edits, cancellation and shutdown during loading. It sleeps on the bounded input channel when no project worker has pending work. The [workspace](../../modules/apps/lsp/src/server/workspace.rs) gives each active manifest its own worker, generation, analysis host and diagnostics. Two query workers share a queue of up to 64 waiting requests. Completion, hover, signatures and immediate navigation take priority. After four interactive requests, a waiting background query runs. Identical waiting semantic-token, CodeLens and inlay requests coalesce within a project generation. Different hint ranges remain distinct. Formatting uses the query queue as soon as a project dialect and document text are available. It can run before semantic analysis is ready. Publication checks the captured generation, open document identity and version under the same lock as other edit results.

Clients that opt into `initializationOptions.folio.multiProject` send workspace folders and optional folder-specific manifest paths. [Discovery](../../modules/apps/lsp/src/server/workspace/discovery.rs) checks the nearest ancestor `folio.toml` up to the workspace folder, then checks `paths.source` and the configured extensions. Loose files use the filesystem root as the boundary. An invalid manifest reports its own error. `folio/ownership` associates a URI with a project or null. `folio/manifestsChanged` triggers rediscovery. Clients without multi-project negotiation retain their startup project for the session.

In multi-project mode the [workspace](../../modules/apps/lsp/src/server/workspace/residency.rs) keeps every project with an open root, a routed PSC dependency or a read-only declaration document. An in-flight declaration request keeps its project available until the read completes. The workspace also keeps the most recently idle project for disk diagnostics and quick reopening. When several projects lose their last input together, the closing document's query owner takes priority.

Retirement or manifest deletion sends `folio/projectRemoved`, cancels pending work and updates diagnostics and watches. A running dependency decode can finish before the worker exits. The session retains a retired project's manifest path so a declaration URI in editor history can reopen it. Reopening reads the current manifest and starts above previously retired generations. Deleting the manifest removes this association.

The workspace [routes each open buffer](../../modules/apps/lsp/src/server/workspace/events.rs) to every active project whose recursive source root contains it or whose selected PSC declarations use it. All consumers share the same text and version. Discovery chooses one project to answer editor requests, with a selected dependency consumer available when the file has no source owner. A rename checks the workspace's live text before analysis and verifies the input versions and open document identities again while sending the edits. Closing and reopening a file invalidates an outstanding edit even if the client reuses its version. A change of query owner cancels the previous owner's pending requests for that document, including requests waiting for analysis. Other projects can continue to consume the same buffer. Completion and CodeLens resolution also check the current owner.

The [workspace diagnostic publisher](../../modules/apps/lsp/src/server/workspace/diagnostics.rs) uses the open document's owner or the deepest active source root for a closed file. An empty result from that owner clears prior diagnostics. Another project cannot overwrite them or clear them when it exits. Closing a changed buffer clears its old diagnostics while the project restores the disk revision. Project loading, lint configuration and other diagnostics without a source are published on the owning manifest. An available field span is converted from the manifest text to the negotiated position encoding. Other project issues attach to the start of the manifest.

The [IDE declaration view](../../modules/tooling/ide/src/presentation.rs) carries the source language, original declaration, owner, type information, documentation and optional facts. A [Reed use](../../modules/tooling/ide/src/reed.rs) can narrow a nullable binding or receive a nullable foreign result. The source signature stays intact. Inferred types, Form read types and differing use-site types stay visible in compact mode. Constants retain their initializer and properties summarize accessors without showing their bodies.

The [LSP renderer](../../modules/apps/lsp/src/server/presentation.rs) groups the owner and declaration first, followed by documentation and a footer for provider details and navigation. Long Papyrus parameter lists wrap at token boundaries. Completion uses the declaration as its detail and omits it from the documentation panel. Clients without Markdown receive plain text. User-authored documentation is escaped before being combined with trusted navigation actions.

Language hover uses the file's Papyrus dialect and lossless token/CST context, independently of successful name resolution. The current Skyrim catalog covers keywords, standard `Hidden`/`Conditional` flags in declaration positions, primitive and primitive-array types, literals, operators, and delimiters. Ordinary identifiers retain semantic declaration hover. `Self` and `Parent` combine their explanations with analyzed types and navigation; array `Length` keeps the checker's intrinsic signature. Token ranges exclude neighboring whitespace and comments. Numeric previews include a directly enclosing unary minus, distinguish subtraction from negation, and decode signed decimal integers and full-width 32-bit hexadecimal bit patterns. Hex previews show the signed value, so `0xFFFFFFFF` displays -1; directly minus-prefixed literals retain signed-magnitude limits. Integer and string previews share Papyrus literal decoding with validation and lowering; HIR re-exports that API. String previews display escaped control characters and describe source values rather than runtime string-cache casing. Invalid or out-of-range values are identified without inventing a value. New hover specifies an integer literal size. Hover does not evaluate arbitrary expressions or establish target acceptance.

Completion receives the bound HIR receiver used by member resolution. `Self` can name fields that another instance of the same type cannot access. Private fields on another object cannot hide its public properties. `Parent` offers callable members, and a script qualifier offers globals. An explicit instance in a global function still exposes its instance methods.

Completion respects lexical block visibility. Local rename distinguishes same-named sibling declarations, remaps declaration identities after edits, and verifies every original binding through reanalysis to prevent capture. Intrinsic completion, signature help, and named-call analysis use `akElement`/`aiStartIndex` for Find/RFind and `asNewState` for GotoState.

Selected dependency PSC snapshots and generated read-only API documents use the same pure language-help query with the project's implemented dialect. The server performs no online lookup. Language descriptions remain prose, examples use Papyrus code fences, and catalog reference URLs render as Markdown links or plaintext URLs. `hover.documentation` controls descriptions, examples, and reference links; `hover.details` controls values and other facts. Other games' keywords or constraints are not added to the Skyrim catalog.

This catalog is an editor aid for the implemented Skyrim dialect, rather than the complete Papyrus specification. The [language](../papyrus.md), [dialect](../papyrus/dialects.md), and [engine](../papyrus/runtime.md) references provide broader rules and source conflicts. Their Fallout and Starfield sections do not extend the current hover catalog. Known catalog/compiler discrepancies and unresolved extension policies are recorded in the [roadmap](../planning/roadmap.md#papyrus-conformance); the catalog is not a guarantee that every described expression can be emitted correctly.

The catalog contains original summaries and small original examples, without vendored wiki text or assets. Its Skyrim references were checked through the CK UESP MediaWiki API; these revision IDs identify the evidence for the descriptions and are separate from game/runtime compatibility verification:

| Creation Kit reference | Revision |
| --- | --- |
| [Keywords](https://ck.uesp.net/wiki/Keyword_Reference) | 12664 |
| [Literals](https://ck.uesp.net/wiki/Literals_Reference) | 25539 |
| [Default values](https://ck.uesp.net/wiki/Default_Value_Reference) | 9273 |
| [Operators](https://ck.uesp.net/wiki/Operator_Reference) | 25698 |
| [Flags](https://ck.uesp.net/wiki/Flag_Reference) | 10064 |
| [Properties](https://ck.uesp.net/wiki/Property_Reference) | 25738 |
| [States](https://ck.uesp.net/wiki/State_Reference) | 26035 |
| [Arrays](https://ck.uesp.net/wiki/Array_Reference) | 24877 |
| [Functions](https://ck.uesp.net/wiki/Function_Reference) | 25052 |
| [Events](https://ck.uesp.net/wiki/Events_Reference) | 25007 |
| [Script structure](https://ck.uesp.net/wiki/Script_File_Structure) | 25811 |
| [Statements](https://ck.uesp.net/wiki/Statement_Reference) | 26036 |
| [Casts](https://ck.uesp.net/wiki/Cast_Reference) | 24921 |

Completion shares the checker's scope, inheritance, instance/global, and import lookup rules. Initial candidates carry inexpensive type details and replacement edits; resolution renders the selected candidate's full signature and documentation without enumerating candidates again. A bounded per-project cache retains eight candidate lists and rejects expired items. External declaration lookups use the analysis index, and HIR readers share immutable results. Built-in state and array operations use the checker's authoritative signature facts. [Signature help](../../modules/tooling/ide/src/symbols/signatures.rs) locates the argument list and separators in the source tree, then selects the bound parameter in declaration order. Labels preserve the spelling and spacing in the displayed signature. Foreign parameter names map to their selected PSC or read-only declaration. Parameter hints omit explicit named arguments and arguments already spelling the parameter name. Reed type hints mark unannotated bindings and inferred function results. Each hint category can be toggled independently.

Completion selects matching prefixes from the checker's ordered name maps before allocating candidates. ASCII semantic candidates and keywords are merged in order without sorting the complete result again; empty-prefix completion still returns the complete candidate set. Expensive completion work cooperatively observes cancellation, including response construction.

Each project publishes an immutable [IDE snapshot](../../modules/tooling/ide/src/snapshot.rs). Concurrent callers share one successful build of each declaration, occurrence, reference and hierarchy index. Cancellation leaves an unfinished index available for retry. CLI diagnostics and IDE positions share the lazy line index of each immutable analysis file. Unchanged parses also retain their outlines. A direct PSC hover uses one parse and one token lookup for declaration and language help. Unchanged bindings can retain file occurrences when the declaration targets and selected APIs also match. Reference and hierarchy lookups use the current snapshot. Implementation queries restrict member inspection to eligible descendants. CodeLens and hover send project-scoped navigation commands that request locations on click. A changed project generation invalidates the command.

[Document and workspace symbols](../../modules/apps/lsp/src/server/symbols.rs) use syntax outlines independently of semantic readiness. A document query uses its live buffer immediately. The first VS Code workspace search supplies `folio/workspaceManifests`. Unopened and retired projects contribute root sources without loading their SDKs. All catalogs share the same open text and client URI for a file in overlapping roots. New, unsaved files enter through the active projects that route them. Subsequent searches reuse folded names and protocol ranges. `folio/symbolFilesChanged` invalidates the affected catalogs.

References use bound symbols, type references, imports, and named-argument labels. Counts cover analyzable root project code, including unsaved root buffers; runtime calls and dependency bodies are outside that count. Implementation navigation includes known derived scripts and compatible callable overrides from selected sources and declaration dependencies. [CodeLens](../../modules/apps/lsp/src/server/editor/features/lenses.rs) shows nonzero reference and implementation counts, including references to Reed enums, flags, variants and Form declarations. A primary script has a source label and an implementation header links to its primary declaration. Hover and CodeLens share the eligibility check for implementation navigation. Global functions cannot be overridden.

Rename supports local variables, parameters, and verifiable root members. Reed also supports named states, enums, flags, their members, typed forms and explicitly exported custom events. Renaming the default declaration updates its own state implementations and checked name references. Starting a rename on an individual state implementation is unsupported. Scripts, accessors, intrinsics, native functions, engine events and inherited or overridden APIs remain protected. Rename requires complete analysis without errors, checks identifier and visibility conflicts, and reanalyzes all proposed edits before returning a versioned workspace edit. The [edit preview](../../modules/tooling/ide/src/rename.rs) shares unedited parses and external declarations. It records cumulative end positions per file while replacing names in source order. Every original binding must preserve its selected declaration at its translated byte range. It cannot prove that runtime strings or consumers outside the project refer to a renamed member.

Open unsaved `.psc` and enabled `.reed` buffers override disk text. Closing a document restores disk state. A primary declaration edit can change the set of selected scripts in a file. When loading a direct PSC dependency, the resolver applies open text to files from the verified directory before extracting declarations. This permits an unsaved correction to an invalid disk header. Mixed results stay out of the shared and persistent declaration caches. Subsequent edits to selected direct PSC dependencies regenerate their declaration API from the open buffers, so hover, signatures, and source locations agree with the edited declaration without analyzing dependency bodies. Only new unsaved scripts within the root project's source directory enter the project graph. Stale results are not published as current diagnostics. Positions default to UTF-16 and can negotiate UTF-8 when the client supports it.

Root sources and direct PSC dependencies support navigation to real source locations. Dependency navigation parses the PSC snapshot loaded for the operation without adding dependency bodies to semantic analysis. Declaration, repository, and PEX inputs show verifiable aliases or carrier provenance. The VS Code client negotiates read-only `folio-declaration:/<project>/<script>.psc` documents, including precise generated member locations and explicit unknown PEX facts; historical generation paths never become file navigation targets.

The Folio client negotiates the custom `folio/declarationContent` request and `folio/projectChanged` notification through initialization options. The request returns the selected API's text and language ID or null when it is no longer available. Clients without that support receive source navigation only. Folio command links are negotiated separately; ordinary LSP clients receive file links where possible. Editor preferences arrive through initialization options and `workspace/didChangeConfiguration` without changing semantic settings or restarting the server. CodeLens and inlay refresh requests respect client capabilities.

Clients can negotiate `initializationOptions.folio.status`. `folio/status` reports the project, manifest, generation, state, phase, message and optional phase counts. While loading, automatic semantic-token, CodeLens and inlay queries return empty results and item resolution reports content modified. Each project retains up to 64 interactive requests for the pending generation. Cancellation and edits discard obsolete work. Publishing the semantic view unlocks interactive queries and refreshes supported automatic features before target checks and lint finish. The initial `ready/checking` transition publishes the semantic view once. Later `ready/checked` or `ready/issues` updates report completed checks without retriggering pending declaration reads. A load failure sends `error/failed`. An unowned file can carry an exclusion reason in `folio/ownership`.

## Session inputs and invalidation

A [project worker](../../modules/apps/lsp/src/server/loading.rs) retains its disk revision, provider graph and analysis host. Opening an unchanged source reuses ready semantics and updates the diagnostic version. The first load starts immediately. Edits invalidate obsolete requests and coalesce in a 40 ms window. One load runs and one update waits per project. A disk revision counter keeps a pending input refresh independent of changes to the editor buffers. An edit can supersede analysis while an SDK decode continues. Generation changes and cancellation are serialized with final query publication.

The [open document registry](../../modules/apps/lsp/src/server/documents.rs) binds each client URI to its resolved path until close. Edits and closes use that identity even if a parent directory disappears or a link changes destination. Different percent encodings of the same path identify the same document. A second alias cannot replace an already open buffer. Diagnostics, navigation and workspace edits prefer the original client URI, and a different disk file cannot claim it while the buffer is open.

Closing a document checks the affected disk file. Diagnostics survive a close only when the result still matches disk. Otherwise the workspace clears the prior version while it reanalyzes. Save and watch events coalesce, and an open root buffer keeps precedence until close. A [targeted refresh](../../modules/project/resolve/src/io/project/refresh.rs) checks existing root files, the manifest, directory membership and resolution. Structural changes, overlapping dependencies and uncertain paths require full selection. While the selection is unchanged, [source projection](../../modules/project/build/src/lib.rs) shares unchanged source records, header diagnostics and parsed files between views. A fully selected declaration bundle is shared with its provider. A partial selection retains only the winning scripts in provider order. A load failure clears current results while keeping input monitoring active.

The editor shares immutable [dependency declarations](../../modules/project/resolve/src/io/dependencies/cache.rs) across project workers. Disk-backed outlines, declaration carriers and PSC declarations can also be read from the disposable [editor cache](../../modules/project/resolve/src/io/editor_cache.rs) under `FOLIO_HOME/cache/lsp` (default `~/.folio/cache/lsp`). Keys cover the format revision, Folio version, relevant interpretation settings and input contents. Unreadable or invalid entries are recomputed. The cache has no automatic eviction. Unsaved changes, PEX projections and semantic analysis stay in memory. CLI builds use their own artifact cache.

The compiler can reuse successfully analyzed source bodies across edits when their bindings remain valid. The worker binds lint rules before publishing the semantic view. Invalid lint settings disable lint for that configuration and produce a project diagnostic. A target planning error preserves source diagnostics and editor queries. Lint and target checks reuse completed HIR inputs only under matching rules and compilation policy. Changes affecting selected APIs, inheritance or script membership can require wider analysis. Diagnostics retain source versions and unchanged publications are suppressed.

## File monitoring

Repository watches cover both candidate carriers for references without a suffix. [Watch planning](../../modules/project/resolve/src/io/watch.rs) and discovery resolve the nearest existing ancestor and append any missing path components. This keeps a newly created candidate comparable to the original watch on Windows. The workspace retains both the declared path and the resolved target so replacing a symbolic link or junction also triggers selection. An ordinary source save still uses its resolved document identity.

Clients supporting dynamic relative-path watches receive registrations for resolved manifests, source directories, and dependency carriers, including dependencies outside the workspace folder. Other clients must forward those changes themselves. The workspace combines identical watches across projects and updates registrations when the set changes.

## Protocol positions and diagnostics

CLI diagnostics, declaration locations, editor positions, and PEX debug lines share [source line boundaries](../../modules/foundation/source/src/lib.rs). LF, CR, and CRLF each advance one line. The byte boundary between CR and LF remains on the preceding line. The editor converts byte columns to the negotiated UTF-8 or UTF-16 units and rejects positions inside a Unicode scalar value.

Debug logs split project preparation into input loading, projection, semantic analysis, and diagnostic/lint collection. Editor query `elapsed_us` starts when the protocol handler receives the request and includes deferred loading and queue waits; separate fields report those waits, context preparation, query work, publication-lock waiting, and response handling. Completion also reports candidate creation and response construction separately. Protocol trace events report response bytes, serialization, output-lock waiting, and writing. Project spans and timings do not contain source bodies or complete metadata objects.

The `modules/apps/lsp/tests/performance.py` tool can use a release binary to report loading, open, close, and edit timings. `--project <directory> --focus <relative.psc>` exercises an existing project through unsaved buffers, including empty/prefixed completion, selected-item resolution, hover, and save refresh. Reports and logs stay under Folio's `.folio/lsp-perf`; project files are not edited. The probe waits for negotiated project readiness rather than treating a transport response as a loading barrier. It does not negotiate the VS Code command links or reproduce concurrent automatic editor requests, so its hover timings do not cover that complete client path. `--compare` checks stable response digests against another report. This opt-in external probe is separate from pure logic unit tests and does not establish real editor or game compatibility.

## VS Code client

The [VS Code extension](../../editors/vscode/src/extension.ts) registers `.psc` and `.reed` with separate file icons, TextMate grammars and comment settings. Without a candidate manifest it skips executable lookup and LSP startup. The first candidate starts one `folio lsp` process for the window. Unowned files retain syntax coloring. Owned files acquire semantic tokens as each project becomes ready. The [token kinds and modifiers](../../modules/tooling/ide/src/symbols.rs) define both the advertised legend and the encoded indices. Read-only bindings keep the same modifier at their uses. Both grammars also color hover examples using the active theme.

Navigation commands validate document schemes and source positions before opening or peeking locations. Trusted Markdown enables only the Folio navigation command allowlist. Read-only declaration buffers refresh on project changes and reconnects. Each affected document tracks its own read. A server cancellation caused by a newer project generation retries when that generation is ready. Closing the document, cancelling the read in the editor or resetting the session retires the request. On reconnect, `initializationOptions.folio.declarationManifests` carries manifest URIs only for open declaration tabs. A virtual document can wake its project even when no physical source remains open. The status item opens Problems for issues and the server output otherwise. Its tooltip includes the active manifest, versions and executable path.

Both icons are packaged in the VSIX. An active file icon theme can override or hide them.

Executable lookup checks the extension setting, then `PATH`, then the repository's `target/debug` build in extension development mode only. The executable and log filter are window settings. Under `folio`, initialization and live settings include the default `editor` and a `folderEditors` list of folder URIs with their resolved editor settings. An explicit manifest override wins, followed by the deepest containing workspace folder. A shared dependency follows the project answering the query. Packaging, installation, publishing, debugging, and settings are documented in the [extension README](../../editors/vscode/README.md). The VSIX contains no Folio executable.

## Repository maintenance

[Rusteward](https://github.com/RhNu/Rusteward) provides Rust formatting, Clippy, source-layout policies, and effective code-line checks across the Cargo workspace. These contributor commands are separate from Folio's Papyrus `fmt` and `lint` operations. The workspace follows the stable Rust channel with rustfmt and Clippy through [`rust-toolchain.toml`](../../rust-toolchain.toml). Cargo manifests use edition 2024 and declare no minimum Rust version.

Install Rusteward once with `cargo install --git https://github.com/RhNu/Rusteward.git --locked rusteward`. Run these commands from the workspace or any member directory:

```powershell
cargo dev format --locked
cargo dev format --check --diff --locked
cargo dev lint --locked
cargo dev check --locked
cargo dev config show --locked
```

`format` applies rustfmt followed by declaration spacing. `format --check --diff` shows the final differences without modifying source. `lint` runs source policies and the managed Clippy profile; `check` verifies formatting and collects lint findings. Add `--manifest-path <Cargo.toml>` to select another workspace, or `--json` for structured diagnostics. `--locked` preserves Cargo.lock during workspace discovery and Clippy.

`rusteward.toml` specifies only the inherited line policy: warn above 650 effective code lines and error above 1,200, with nonfatal line warnings. Formatting and lint use Rusteward defaults, including the managed `all`/`pedantic` Clippy profile, declaration spacing, `mod-rs`, and external unit-test modules. Keep this configuration free of project-specific formatting and lint overrides. User-level Rusteward configuration participates in normal layering; use `config show` to confirm that a local profile has not overridden these defaults.

Effective code lines contain Rust token content: blank lines, comment-only lines, BOM, and shebang are excluded; nonblank contents of multiline literals count. The same thresholds apply to production code, tests, and shared test helpers. Split files that exceed the hard limit by responsibility. Rusteward scans authored workspace Rust sources, including tests and inactive feature code, and skips symlinks, Cargo output, generated files, and its default excluded directories. See the [Rusteward reference](https://github.com/RhNu/Rusteward/blob/main/docs/features.md) for scan boundaries and the authoritative default profiles.

Rusteward returns status 0 for passing checks, 1 for formatting or lint failures, and 2 for operational errors. Clippy warnings fail the check; custom rule warnings remain nonfatal under the default policy.

The [`ci` workflow](../../.github/workflows/ci.yml) installs the repository-selected Rust toolchain and Rusteward through `RhNu/Rusteward@main`, then runs `cargo dev check --locked` on Ubuntu and Windows.

Pushing any Git tag publishes a Windows x64 build after both checks pass. The release job builds the tagged revision with `cargo build --release --locked --package folio-cli --bin folio`. It reads the `folio-cli` version from Cargo metadata and packages `folio.exe` at the root of `folio-<version>-windows-x64.zip`. The executable includes the `lsp` subcommand. The job creates a GitHub Release with generated notes if needed. For an existing release it uploads or replaces only the matching ZIP, preserving the release notes and other assets. Branch pushes, pull requests and tag deletions skip publication.

## Rust test organization

Unit tests of individual functions, module behavior, or private implementation details use a separate child module file named `tests.rs`. The parent declares `#[cfg(test)] mod tests;`; alternative entry names and inline unit test modules are not used. Crate-root units use `src/tests.rs`. Units for another module use `<module>/tests.rs`, such as `src/manifest/tests.rs` for `src/manifest.rs`.

When a unit suite grows too large, keep `tests.rs` as its entry and declare responsibility-based child modules in the corresponding `tests/` directory. For example, `src/manifest/tests.rs` can declare `mod parsing;` to load `src/manifest/tests/parsing.rs`.

Comprehensive tests that cover a crate's complete public workflow belong in its `tests/` directory beside `src/`. Each entry is a Cargo test target named for its responsibility and imports the crate's public API. Public parser and codec contracts, semantic analysis, HIR, shared MIR, Skyrim lowering, PEX emission, and project resolution and planning are tested this way with in-memory inputs. Private function and boundary units remain inside their owning source modules. Mixed suites are split according to what each case exercises, without dropping assertions or exposing private production APIs solely for testing.

Shared fixtures and independent test evaluators live under the test trees, normally `tests/common/support.rs`. An internal unit suite can reference a shared fixture through a test-only helper module. Helpers are not standalone Cargo test entries or production APIs. Unit and comprehensive suites can both test pure logic; their placement alone does not imply real filesystem, process, protocol, editor, or game coverage. External verification still requires the separately authorized workflow and any unresolved results remain in the roadmap.
