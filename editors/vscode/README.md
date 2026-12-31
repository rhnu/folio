# Folio for VS Code

This extension recognizes Papyrus `.psc` files and experimental Reed `.reed` files. Each language has its own syntax highlighting, file icon, comment commands and bracket pairs. Both use the same project discovery and `folio lsp` connection.

For Papyrus, the server provides diagnostics, rich declaration and language hover, completion, signature help, references, inheritance navigation, CodeLens, parameter hints, verified rename, document and workspace symbols, semantic highlighting and document formatting.

TextMate highlighting uses conventional scopes. The server can refine functions, events, types, properties, parameters and variables with standard VS Code semantic token types. File icon themes can override or hide the default icons.

## Package and install locally

The extension requires VS Code 1.150.0 or later. To build the VSIX, use Node.js 22 or later and run the following commands from this directory.

```powershell
npm ci
npm run package
code --install-extension .\folio-vscode-0.8.0.vsix
```

Packaging compiles TypeScript and generates `folio-vscode-<version>.vsix`, with the version taken from `package.json`. Use that filename if the package version differs from the example. VS Code also supports **Install from VSIX** in the Extensions view. Repackage and install a new VSIX after changes.

The VSIX contains only the client. For project features, install the matching Folio executable separately and add it to `PATH`, or configure `folio.server.path`. Standalone syntax highlighting works without the executable.

## Open a project

Open a `.psc` or `.reed` file directly, a project folder, or a parent folder containing several Mods. For example, opening `Skyrim` lets you edit `mods/Essence/src/papyrus` and `base/plugin/src/papyrus` together. Each uses the `folio.toml` in its own project.

TextMate coloring is available immediately. The extension looks for the nearest `folio.toml` up to the enclosing workspace folder, or up to the filesystem root for a loose file. With no candidate manifest it skips executable lookup and server startup. Creating, changing, or removing a manifest triggers rediscovery for open files.

The first candidate starts one language server for the window. Folio analyzes `.psc` files in the project's source directory and includes `.reed` files when `experimental.reed` is enabled. Files outside all project sources and selected PSC dependencies keep syntax highlighting alone. Each project has separate diagnostics, progress, and symbol resolution. A missing SDK or invalid manifest is a project error. Other projects remain available.

The [Reed language guide](https://github.com/RhNu/Folio/blob/main/docs/reed.md) describes the built-in modules. Reed includes `CK`, `ActorValues`, `CombatStates`, `SitStates` and `SleepStates` by default. Set `skse = true` under `[languages.reed]` for `Menus`, `CameraStates`, `Keys`, `ControlNames`, runtime flags operations and typed ModEvent subscriptions. SDK declarations still come from project dependencies. Go to Definition opens built-in modules as read-only Reed sources. A `kind = "reed"` dependency opens the actual shared file. You can edit it directly. Automated rename from one consumer cannot update other projects, so it excludes shared files.

The server watches resolved manifests, source directories and dependencies, including external files, local repository entries and candidate paths that do not yet exist. It updates these watches when project inputs change. Opening another file in a loaded project reuses the session's semantic view when the inputs match.

Projects can share unchanged SDK declarations. For later sessions Folio stores reusable editor data under `~/.folio/cache/lsp`, or `FOLIO_HOME/cache/lsp` when configured. Folio checks the inputs before reuse and rebuilds missing or unreadable entries. This cache is disposable and separate from the declaration repository and build outputs.

Definition and declaration navigation opens the physical `.psc` or `.reed` file that contains a project declaration. PSC directory dependencies open the selected `.psc` source. Unsaved edits to existing PSC dependency declarations update their API and navigation positions without analyzing dependency bodies. Declaration files, repository entries, and PEX dependencies open a read-only API view with selected provider information. Historical generation paths are descriptive and never treated as files on the local machine. Each project has its own read-only documents, even when two Mods select different declarations for the same script.

## Experimental Reed files

VS Code selects the **Reed** language mode (`reed`) for `.reed` files. To include them in your project, enable the language in that project's `folio.toml`.

```toml
[experimental]
reed = true
```

Save the source under the project's source directory, normally `Source/Scripts`. The project-level `.folio/` directory holds generated data.

```reed
script Charges {
    export property Remaining: Int = 3 {
        private set;
    }
}

impl Charges {
    pub property IsEmpty: Bool => Remaining == 0;
}
```

Reed identifiers are case-sensitive. Braces delimit blocks, and ordinary statements end with a semicolon. Use **Toggle Line Comment** for `//` and **Toggle Block Comment** for `/* … */`. Papyrus files retain their existing syntax and comment commands. The experimental language can change incompatibly across releases.

The outline shows each `script`, `impl` and `module` in its own file. Use **Go to Definition** on an `impl` name to open the main script, or on a call to open the member's declaration. Completion respects imports in the current declaration and the permissions of each member and accessor. Papyrus callers see only the exported interface.

Enabled Reed files support diagnostics, declaration and language hover, references, signature help, semantic highlighting, parameter hints, CodeLens and verified rename. Renaming a member preserves its import aliases. To rename the member, start from its declaration or an unaliased use.

Hover on a helper call for that script's expansion decision and external global call sites. Known waits describe their timers and possible access to shared fields or properties after resumption. A repeated form lookup shows the number of read sites in its body. These notes appear with hover details enabled.

Type `event` in a state to complete an available event with its parameters. An empty implementation ends with `;`. In a typed `RegisterForModEvent` call, completion in `nameof` uses the event's payload. Put the cursor on a missing callback name and choose **Quick Fix** to create the exported event in the current script.

Reed highlights loop headers, array patterns, interpolated expressions, `defer`, `nameof` and `stateof`. Hover over a keyword, annotation, built-in type, literal or operator for a Reed explanation and relevant examples. For example, hovering over `..` in a loop explains the range bounds. Inside an array pattern it explains how to skip slots. Hovering over a name in `nameof(OnStart)` or `stateof(Ready)` shows its declaration. Keyword completion also includes short explanations.

The outline lists `enum` and `flags` types with their variants. Type the name followed by a dot to complete a variant. Hover over `|` in a `match` arm to see how alternatives work, or over the same operator in a mask expression to see how it combines bits. Hovering over a `form` reference shows the plugin filename, local FormID and nullable result type.

Use **Format Document** or enable **Editor: Format On Save** to format `.reed` files. The formatter uses four spaces per level, preserves comments, strings and line endings, and leaves incomplete syntax untouched. The same rules apply to `folio fmt --check` and `folio fmt --write` in a project with Reed enabled.

## Editor information and navigation

Hover starts with the owner and declaration. Documentation follows the signature, with provider information and navigation at the bottom. Inside a successful guard, a parameter declared as `Actor?` can be used as `Actor`. A call to a Papyrus API keeps its original declaration and shows the result type that Reed sees. When the selected SDK supplies a nullability contract, hover includes its source and version. These type notes stay visible when optional details are hidden. Papyrus `{ ... }` documentation is available from local sources, direct PSC dependencies, and newly generated declaration files. Existing PEX documentation strings are also preserved. Old declaration files remain readable; regenerate them to recover documentation from the original sources.

Language help works offline. Reed examples use Reed syntax and link to the language guide. Papyrus keywords, standard declaration flags, built-in types, literals and operators link to Creation Kit references. Papyrus help also works in selected PSC dependencies and read-only API documents.

Both languages show source literal values, including signed numbers, hexadecimal integers and decoded string escapes. Dynamic expressions and runtime string casing are outside the scope of these previews. The current instance and parent keep their analyzed types, and array `Length` keeps its intrinsic signature. Comments and whitespace do not trigger help. The documentation setting controls descriptions, examples and reference links. The details setting controls literal values and other extra facts.

CodeLens above script headers shows the source label, parent navigation, derived scripts and project references. A Reed `impl` header links to its primary script. Members show references and eligible overrides. Reed enums, flags, variants and Form declarations also have reference counts. Empty counts are hidden. Clicking a CodeLens count or a hover link requests the corresponding locations for that project revision. Reference counts cover root project code and open root buffers. They exclude runtime calls and dependency bodies.

Once the server has started, the first workspace symbol search discovers manifests across the workspace so it can include unopened Mods. Subsequent searches reuse the source index. File changes invalidate the affected entries. Opening an individual file does not require a recursive workspace search.

Completion follows visible local, inherited, imported and selected dependency declarations. The selected item shows its signature once, with supporting documentation. Both languages include keyword descriptions. Signature help follows the innermost argument list and the bound parameter, including named arguments. Unknown PEX defaults appear as `= ?`. Parameter-name hints omit named arguments and obvious labels. Inferred-type hints appear after unannotated Reed bindings and function parameter lists when a result type is known.

Rename handles locals, parameters and verifiable root members after checking conflicts and reanalyzing the proposed changes. In Reed you can also rename a declared state, a module event or an explicitly exported custom event. A module event rename preserves the literal name sent by the external mod. Start a member rename at its default declaration to update its state implementations and checked references such as `nameof(OnStart)`. Scripts, individual state implementations, native APIs, engine events, inherited or overridden APIs, dependency declarations and unresolved projects are rejected. Review ordinary strings and consumers outside the project separately.

The Folio status item follows the active source, declaration or loaded manifest. **Checking** means semantic features are available while target checks and lint finish. A check mark indicates that the checks finished without errors or warnings. Click a problem or loading error to open **Problems**. Project-wide errors appear under `folio.toml`, at the affected field when known. Other statuses open the output panel. Hover for the manifest, executable path and versions. **Syntax only** explains why a file has no project.

**Folio: Show Language Server Output** and **Folio: Restart Language Server** are available in the Command Palette. A restart retains project identities for open read-only declarations even when you close the last source tab. An unavailable view displays a message until it can be refreshed.

Repeated notifications refresh open declaration documents only for the affected projects. If another edit interrupts a refresh, Folio retries that document when the project is ready. Closing the document or cancelling the request stops the retry. Reconnecting resets revision tracking and discards responses from the previous connection. At the output channel's Debug level, document and workspace symbols, completion, completion resolution, hover, and signature help report their full client wait in milliseconds. Server debug logs distinguish loading and queue waits from query work. Protocol Trace logs add serialization and output timings. These measurements exclude editor rendering time.

## Settings

| Setting | Purpose |
| --- | --- |
| `folio.server.path` | Absolute path to the Folio executable or its directory; lookup continues to `PATH` if unavailable |
| `folio.server.manifestPath` | Leave empty for automatic discovery. An absolute or folder-relative path overrides discovery for that workspace folder |
| `folio.server.logFilter` | Server logging filter; defaults to `info` |
| `folio.editor.hover.documentation` | Show declaration/language documentation, language examples, and reference links; defaults to `true` |
| `folio.editor.hover.details` | Show literal values, provider facts, limitations, and navigation links; defaults to `true` |
| `folio.editor.codeLens.enabled` | Enable Folio CodeLens; defaults to `true` |
| `folio.editor.codeLens.references` | Show project reference counts; defaults to `true` |
| `folio.editor.codeLens.implementations` | Show parent, derived-script, and override navigation; defaults to `true` |
| `folio.editor.codeLens.source` | Show script origins and links from Reed implementations to primary scripts. Enabled by default |
| `folio.editor.inlayHints.parameterNames` | Show parameter-name hints. Enabled by default |
| `folio.editor.inlayHints.inferredTypes` | Show inferred Reed binding and result types. Enabled by default |

Changing `folio.server.*` settings or workspace folders restarts an active server. The executable and log filter apply to the window. Set `folio.server.path` and `folio.server.logFilter` in user or workspace settings. Each workspace folder can override its manifest and `folio.editor.*` preferences. The explicit manifest override takes precedence, followed by the deepest containing folder. Loose projects use the window defaults. Editor preferences apply live. VS Code's `editor.codeLens` and `editor.inlayHints.enabled` also control visibility. Lookup checks `folio.server.path` and then `PATH`. Only an extension development session falls back to the repository's `target/debug/folio` or `folio.exe`.

If the configured location is unavailable, the output panel records the source actually used. LSP messages use stdout and logs use stderr. Projects outside the repository can use a Folio executable on `PATH` or an explicit `folio.server.path`.

## Debug from the repository

1. Install JavaScript dependencies in `editors/vscode`, then open the repository in VS Code.
2. Select **Folio: Debug VS Code extension** in Run and Debug, then press F5. The prelaunch task builds the extension and Folio; the development host opens `fixtures/editor-project`.
3. Open `Source/Scripts/FolioArenaController.psc`. Use **Go to Definition** on `RecordAward` to open its Reed implementation in `FolioLedger.reed`. The **Folio Language Server** output panel reports connections and errors.
4. To debug the server, select **Folio: Attach to LSP process** in the repository window and choose the Folio process. This launch configuration requires CodeLLDB.

Restart the F5 session after changing extension or Rust code. **Folio: Restart Language Server** in the Command Palette restarts the server using the current binary.

## Publish

`npm run publish` compiles the client and invokes `vsce publish` to upload it to the VS Code Marketplace. The `folio-local` publisher in `package.json` is a local testing placeholder. Before publishing, select a registered publisher ID, update the version, and configure authentication according to the [VS Code publishing guide](https://code.visualstudio.com/api/working-with-extensions/publishing-extension). Publishing credentials are not stored in this repository.

The shared server behavior and protocol boundaries are described in `docs/architecture/tooling.md` in the Folio repository.
