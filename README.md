# Folio

[English](README.md) | [Simplified Chinese](README.zh.md)

Folio builds Skyrim Papyrus projects and helps you inspect, edit and recover compiled scripts. It reads `folio.toml`, loads local sources and declaration dependencies, checks Skyrim Papyrus and optional [Reed sources](docs/reed.md), and generates PEX files for the root project. Checking, building, formatting, linting, and editor services share the same project context.

## Quick start

On Windows x64, download `folio-<version>-windows-x64.zip` from [GitHub Releases](https://github.com/RhNu/Folio/releases). Extract `folio.exe` and add its directory to `PATH`. The same executable provides the CLI and the language server (`folio lsp`).

Create and build a project with these commands.

```powershell
folio new MyMod
cd MyMod
folio check
folio build
folio verify
```

`folio new` creates a manifest and a starter script under `Source/Scripts`. To initialize an existing directory, run `folio init --name MyMod` there. Project commands find the nearest `folio.toml` by searching upward from the current directory; use `--manifest-path <path>` to select one explicitly.

By default, Folio reads `.psc` files from `Source/Scripts`, writes the root project's `.pex` files to `Scripts`, and keeps disposable caches and build records in `.folio`. Papyrus output filenames preserve the source spelling, so `MyQuest.psc` produces `MyQuest.pex`. Papyrus script lookup remains case-insensitive. Dependencies supply script declarations or local Reed modules. Folio does not deploy files to the game directory.

## Experimental Reed language

To use [Reed](docs/reed.md) on its own or alongside Papyrus, add this switch to `folio.toml`.

```toml
[experimental]
reed = true
```

Folio always recognizes `.psc` files and includes `.reed` files when this switch is on. Reed includes [number, array and actor helpers](docs/reed.md#built-in-modules) by default. Projects that use the SKSE modules (including `Forms` and `Strings`), runtime flags operations or typed ModEvent registrations can set `skse = true` under `[languages.reed]`. Supply the SDK declarations separately. Reed settings may change incompatibly between releases.

A `.reed` file can declare multiple scripts. Each `script` produces one PEX and owns its storage. An `impl` can add methods in another file. A `module` supplies helpers to its callers. Reed uses braces, case-sensitive names, expression blocks and nullable references. Only exported interfaces are visible to Papyrus. When porting a Papyrus field, use [`@unmangled`](docs/reed.md#preserving-field-names) to keep its storage name in PEX.

While Reed is experimental, releases may replace or remove syntax without keeping the old spelling. The [language design principles](docs/reed.md#language-design-principles) favor a few composable rules and Creation Kit naming conventions.

Reed supports [array literals and string interpolation](docs/reed.md#array-literals-and-interpolation). Use [`for` loops](docs/reed.md#iteration) to traverse arrays and integer ranges in either direction. Use `for let` to skip empty object slots or [`items?[i]`](docs/reed.md#nullable-references) to check a single index. Both `for` and `while` support `break` and `continue`.

Use [`import extension`](docs/reed.md#extension-imports) to call a module function or Papyrus global on its first argument. Check [membership](docs/reed.md#membership) with `in` or `!in`, including half-open and closed integer ranges. Chain [conditional bindings](docs/reed.md#conditional-bindings-and-array-patterns) with commas and use [`??=`](docs/reed.md#nullable-references) to assign only when a value is absent.

A [`guard`](docs/reed.md#conditional-bindings-and-array-patterns) can combine `let` bindings and Boolean tests with one early exit. Array patterns can bind slots, skip them with `_` or compare them with an existing local such as `(player)`. Use a `match` arm guard to test the captured values. [`defer`](docs/reed.md#deferred-cleanup) runs cleanup on scope exit. [`nameof` and `stateof`](docs/reed.md#checked-runtime-names) check callback and state names in Reed and selected Papyrus declarations. End an empty event or procedure with `;` to emit an empty implementation.

Use [`match` and named enum values](docs/reed.md#match-and-enumerations) for menu choices and [`flags`](docs/reed.md#flags) for integer masks. A [typed `form` reference](docs/reed.md#typed-form-references) looks up a plugin record on each read and returns a nullable value.

## Commands

| Command                      | Purpose                                                    |
| ---------------------------- | ---------------------------------------------------------- |
| `folio check`                | Check semantics and target feasibility without writing PEX |
| `folio build`                | Generate and publish PEX for the root project              |
| `folio fmt`                  | Check both languages or apply with `folio fmt --write`     |
| `folio lint`                 | Report configurable Papyrus suggestions                       |
| `folio tree`                 | Show dependencies and script provider selection            |
| `folio metadata`             | Describe the resolved project; JSON is the default         |
| `folio verify`               | Verify the latest successful build and its outputs         |
| `folio pex`                  | Inspect, compare, disassemble, decompile and patch scripts |
| `folio declarations list`    | List declarations in the local repository                  |
| `folio lsp`                  | Start the language server                                  |

The final PEX encoding step can reveal additional layout limits after `check`. Use `folio verify` to check the generation and file digests recorded by the last successful build.

## Working with compiled scripts

`folio pex` reads Skyrim PEX 3.0 through 3.2 directly from files, directories and v104/v105 BSA archives. Supply multiple paths to search multiple sources. Each copy keeps its own identity. Archives are read-only. Folio neither repacks them nor chooses a mod load order.

```powershell
folio pex info Example.bsa --entry scripts/Quest.pex
folio pex dump Quest.pex --member Scene.OnUpdate
folio pex find Scripts --call RegisterForSingleUpdate
folio pex refs Scripts Example.bsa --plugin Example.esp --form-id 0x951
folio pex deps Quest.pex --resolve API.fdecl
folio pex check Scripts --format json
```

For small edits, export a self-contained listing, edit the desired instruction and reassemble it. An unedited Folio listing preserves the original bytes. Use `--syntax ck` for a CK-compatible `.pas` listing, or `normalize` to explicitly rebuild the string table and binary layout.

```powershell
folio pex disasm Quest.pex -o Quest.fpas
folio pex asm Quest.fpas -o Edited.pex
folio pex diff Quest.pex Edited.pex --source
```

Use `folio pex decompile Quest.pex -o Quest.psc` to recover source. A matching `--resolve Quest.psc`, declaration bundle or `--project` can restore missing defaults and event declarations. Incomplete results use `.psc.partial` and include instructions and reasons. To recompile a complete script, place the edited PSC in a project with its dependencies and run `folio build`.

To change a single body, export it, edit the fragment and run the patch command in a project with the required declarations.

```powershell
folio pex decompile Example.bsa --entry scripts/Quest.pex --member Scene.OnUpdate -o Edit.psc
folio pex patch Example.bsa --entry scripts/Quest.pex --member Scene.OnUpdate --source Edit.psc
```

The patch goes to `.folio/patches/<digest>/Scripts/Quest.pex`. Keep a copy of any result you need before clearing project state. See [PEX commands](docs/architecture/tooling.md#pex-tools) for selectors, output rules and limitations.

## Project configuration

Only the package name and version are required. The version identifies your project. The manifest uses the installed compiler's fields and defaults without a schema version. Unknown fields are errors.

```toml
[package]
name = "my-mod"
version = "0.1.0"
```

Use `[paths]` to change the source or output directory. The default `skyrim-se` target selects Skyrim Papyrus and generates PEX with debug information. The optional `[build]` table controls `target`, `debug-info` and `user-flags`. Papyrus call behavior is configured under `[languages.papyrus]`. See [manifest settings](docs/architecture/project-model.md#manifest) for examples.

API dependencies can be PSC directories (`psc`), experimental PEX directories (`pex`), declaration files (`decl`), or entries in the user-level declaration repository (`repo`). Later dependencies override earlier scripts as whole units. Root project sources take precedence over every dependency. The project remains responsible for the required runtime implementations. With Reed enabled, `kind = "reed"` loads a local file or directory of [shared modules](docs/reed.md#sharing-module-sources) for compilation into the consuming scripts.

A mod's PSC directory can be used directly without adding a manifest to it:

```toml
[[dependencies]]
name = "other-mod"
kind = "psc"
path = "../OtherMod/Source/Scripts"
```

`decl` accepts schema 2 declarations in JSON and binary `.fdecl` files. `repo` resolves declarations under the user's `.folio/repo`; an absolute `FOLIO_HOME` changes that location. Generate CK and SKSE declarations from your own local sources and select them explicitly. PEX directory dependencies require `[experimental] pex-dependencies = true` and expose only API facts recoverable from the binary. See [Projects and dependencies](docs/architecture/project-model.md) for configuration, generation commands, and limitations.

## Language and editor support

[Papyrus language reference](docs/papyrus.md) documents the Skyrim baseline, [game dialect differences](docs/papyrus/dialects.md), and [engine semantics](docs/papyrus/runtime.md), with sources and unresolved specification questions. Folio implements the `skyrim` Papyrus dialect and `skyrim-se` generation target. Papyrus source and dependency declarations allow defaults before required parameters and share validation for literal defaults, property forms, and declaration flags; analysis checks lexical scopes, conversions, accessor permissions, and inherited contracts. [Compiler pipeline](docs/architecture/compiler.md) describes the implementation. Folio extensions and unresolved CK/engine verification remain explicit in the reference and [conformance roadmap](docs/planning/roadmap.md#papyrus-conformance). [Tools and editor services](docs/architecture/tooling.md) covers formatting, lint, diagnostics, navigation, and the language server's project model.

The client requires VS Code 1.150.0 or later. It recognizes `.psc` and `.reed` files and provides file icons, syntax and semantic highlighting, declaration hover with documentation and source links, offline Skyrim language hover for keywords, built-in types, literals, and operators, completion, signature help, references, inheritance navigation, CodeLens, parameter hints, inferred Reed types, verified project renames, symbol search, and formatting. Papyrus language hover includes literal values, examples, and Creation Kit reference links in source and read-only API documents. Dependencies without PSC source open as read-only API declarations. It uses a configured Folio executable or directory, then searches `PATH`. To package the client, run `npm ci` and `npm run package` in `editors/vscode`. The VSIX does not include the Folio executable. See the [extension README](editors/vscode/README.md) for installation, settings, debugging, and publishing.

Reed hover explains keywords, annotations, built-in types, literals and operators with examples and links to the language guide. [Call details](docs/reed.md#inspecting-a-call) show inline decisions, known waits and repeated form lookups. Event completion uses the selected contract and a quick fix can create a missing ModEvent handler. The extension shows TextMate highlighting immediately. It starts one language server for the window when it finds a candidate `folio.toml`. You can open a parent folder containing multiple Mods. The nearest manifest's source directory and Reed switch determine which scripts belong to each project. Selected PSC and shared Reed dependencies also receive project services.

Document outlines can appear while the project loads. The first workspace symbol search discovers unopened projects and indexes their source declarations without loading their SDKs. The status bar follows the active file and distinguishes loading, background checks and problems. Project-wide diagnostics appear under `folio.toml`. Semantic highlighting, CodeLens and inlay hints refresh when the semantic view is ready. Projects share unchanged SDK declarations. The editor reuses disk-backed outlines and declarations across sessions under `FOLIO_HOME/cache/lsp` (default `~/.folio/cache/lsp`).

## Development

Rust crates live under `modules/<domain>/<crate>`; the VS Code client lives in `editors/vscode`. Start with the [architecture overview](docs/architecture/overview.md), then read the relevant domain guide:

- [Projects and dependencies](docs/architecture/project-model.md): manifests, declarations, and provider selection.
- [Compiler pipeline](docs/architecture/compiler.md): analysis, lowering, and PEX generation.
- [Builds and artifacts](docs/architecture/build-artifacts.md): fingerprints, caches, and output publication.
- [Tools and editor services](docs/architecture/tooling.md): CLI, LSP, formatting, lint, and repository maintenance.

[AGENTS.md](AGENTS.md) contains project constraints. Keep both README language versions and the affected domain guide aligned with public configuration or behavior changes. Outstanding work and verification gaps belong in the [roadmap](docs/planning/roadmap.md).

The workspace tracks stable Rust with rustfmt and Clippy. Use [Rusteward](https://github.com/RhNu/Rusteward) for Rust formatting and quality checks. Install it with `cargo install --git https://github.com/RhNu/Rusteward.git --locked rusteward`, then run:

```powershell
cargo dev format --locked
cargo dev check --locked
```

Formatting, Clippy, module layout, and external unit-test checks use Rusteward's default rules. `rusteward.toml` preserves the project's effective code-line thresholds: warnings above 650 lines per file and errors above 1,200; line warnings do not fail the check. See [Repository maintenance](docs/architecture/tooling.md#repository-maintenance) for commands, configuration, and CI.

## License and provenance

Folio uses [GNU GPL version 3](LICENSE). [Declaration generation](docs/architecture/project-model.md#generating-declarations) explains local API sources and attribution. Third-party SDKs, game scripts, and other assets remain subject to their own use and distribution terms.
