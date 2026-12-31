# Projects and dependencies

`folio.toml` defines a Folio project. Project discovery searches upward from the current directory for that exact filename, unless `--manifest-path` selects a manifest. A project has one source root and one output directory. Relative filesystem paths are resolved from the manifest directory.

## Manifest

Only `package.name` and `package.version` are required. Both are nonempty strings that identify the root project. The manifest has no schema version. The installed compiler applies its current defaults and rejects unknown fields. Settings use named TOML tables.

The [manifest reader](../../modules/project/resolve/src/manifest.rs) resolves the
target, flag allocation, argument policy and debug setting into a typed
[compilation context](../../modules/project/model/src/domain.rs).
[Project resolution](../../modules/project/resolve/src/io/project.rs) selects
whole scripts and applies editor buffers before exposing a revision.
The [analysis snapshot](../../modules/project/build/src/lib.rs) ties those
selections to the exact text and external declarations used for queries.

The default and only supported `build.target` is `skyrim-se`. Its [ABI](../../modules/foundation/profiles/src/lib.rs) selects the Skyrim Papyrus dialect for source files and declarations. Both Papyrus and Reed compile to PEX. The [dialect reference](../papyrus/dialects.md) also documents Fallout and Starfield requirements. A declaration dependency cannot enable another game's grammar or ABI.

The following example includes optional tables to illustrate where each setting belongs.

```toml
[package]
name = "example-mod"
version = "0.2.0"

[paths]
source = "Source/Scripts"
output = "Scripts"

[languages.papyrus]
fill-missing-arguments = false

[build]
target = "skyrim-se"
debug-info = true
user-flags = ["ProjectFlag"]

[lint.rules]
"papyrus.prefer-truthy-none-check" = "warning"
```

The source and output paths default to `Source/Scripts` and `Scripts`. Both must be relative directories within the project, must not overlap, and must not point into `.folio` or contain symbolic links or other reparse points. Use `/` between components. Empty segments, colons, backslashes and components ending in a space or dot are invalid. The source directory must exist. The build creates the output directory.

`build.user-flags` defaults to an empty list. It defines custom flags for Papyrus declarations and contributes to the flag table of every generated PEX, including those from Reed. A string declares a flag by name. A table can also specify the bit and allowed declaration sites.

```toml
[build]
user-flags = ["ProjectFlag", { name = "ApiTag", bit = 7, scopes = ["script", "function"] }]
```

Allowed scopes are `script`, `property`, `variable`, and `function` (including events). Omitted scopes mean all four. Bits 0 and 1 are reserved for built-in Hidden and Conditional; custom bits must be unique in 2–31. Omitted bits are allocated in case-insensitive name order from unused bits. Names must be ASCII identifiers and cannot redeclare keywords or built-in flags. Duplicate names, bits, scopes, empty scopes, and unsupported fields are errors. Metadata exposes flag definitions as objects. The normalized definitions participate in semantic inputs and build identity. Folio does not load `.flg` files.

`languages.papyrus.fill-missing-arguments` defaults to `false`. Omitting a required argument is an error. Enabling this option supplies type defaults at Papyrus call sites and emits a warning without changing the function signature. Reed callers must still provide required arguments.

`build.debug-info` defaults to `true` and controls PEX function and line mappings. Both debug information and argument filling contribute to the build fingerprint. Lint severities are `off`, `info`, `warning`, and `error`. They do not change compilation validity for `check` or `build`.

## Experimental Reed sources

The optional `[experimental]` table contains only Boolean switches. Both `reed` and `pex-dependencies` default to `false` and work independently. To enable Reed in a mixed or Reed-only project, set `reed` in the root manifest.

```toml
[experimental]
reed = true
```

The optional `[languages.reed]` table requires `experimental.reed = true`, regardless of table order. Its Boolean `skse` setting defaults to `false`.

```toml
[languages.reed]
skse = true
```

The root setting selects [built-in modules](../reed.md#built-in-modules), runtime flags operations and module event contracts for project analysis, editor buffers and builds. Dependencies remain explicit. Selecting SKSE declarations alone leaves the option off, and enabling it does not fetch declarations or install the runtime. Explicit SDK calls resolve through the selected declarations in either mode. The [build fingerprint](../../modules/project/build/src/fingerprint.rs) includes the option and the selected built-in sources. The [Reed language](../reed.md) and its settings may change incompatibly.

The [source scan](../../modules/project/resolve/src/io/scan.rs) and editor buffers recognize `.psc` unconditionally and `.reed` when Reed is enabled. Extension matching ignores ASCII case. If Reed is disabled, a mixed root selects only Papyrus. A root containing `.reed` files and no `.psc` files reports a configuration error before an empty build could remove previously published scripts. Declaration dependencies keep their own file filters.

A Reed file can contain several primary `script` declarations. `impl` fragments contribute members to a script in the same project, and `module` declarations supply compile-time helpers. A file containing only these declarations still contributes source text and diagnostics. The [resolver](../../modules/project/resolve/src/graph.rs) registers one provider per primary script and retains the name's source range. The root package's `language` field in metadata is `papyrus` or `reed` for a single language and `null` for mixed sources.

An [editor buffer](../../modules/project/resolve/src/io/project.rs) or an [on-disk edit](../../modules/project/resolve/src/io/project/refresh.rs) can change the set of primary declarations without changing any paths. The resolver retains the [parsed disk sources and active edits](../../modules/project/resolve/src/io/project/syntax.rs) separately. A disk refresh can reuse a tree from either set when the canonical path and full text match. This includes a saved buffer becoming the new disk revision. Selection still uses the new manifest, roots and declarations.

The resolver compares changed primary names and source ranges with the current selection. A body edit can keep the selection even after an earlier rename. Moving a primary refreshes its location. Removing a primary through an edit can make a previously shadowed dependency visible again.

## Dependency inputs

Each `[[dependencies]]` entry declares an independent input, in manifest order.

| Kind | Path | Loading behavior |
| --- | --- | --- |
| `psc` | PSC directory | Recursively extract script APIs; decode UTF-8 by default or use `encoding = "windows1252"` |
| `pex` | PEX directory | Experimentally recover API facts present in the binary |
| `decl` | Declaration file | Detect JSON or binary `.fdecl` encoding from the contents |
| `repo` | Logical repository path | Find a declaration file in the local repository, then use the same declaration decoder and analysis path |
| `reed` | One `.reed` file or a module directory | Compile [shared module sources](../reed.md#sharing-module-sources) in the root project with `experimental.reed = true` |

`name` is a unique source alias within the manifest. It need not match the declaration contents. Dependencies have no package version field, do not load another project's manifest, and do not resolve transitive dependencies. Paths for `psc`, `pex`, `decl` and `reed` must be relative to the manifest directory and may use `..` to reach sibling projects. For SDKs on another drive, [generate declarations](#generating-declarations) in the local repository and use a `repo` dependency. The `encoding` option applies only to `psc`.

```toml
[[dependencies]]
name = "ck"
kind = "repo"
path = "ck/1.6.1170.0"

[[dependencies]]
name = "skse"
kind = "repo"
path = "skse/2.2.8"

[[dependencies]]
name = "other-mod"
kind = "psc"
path = "../OtherMod/Source/Scripts"

[[dependencies]]
name = "shared-api"
kind = "decl"
path = "../Declarations/shared-api.fdecl"
```

The four API inputs above become the same declaration model before script selection and semantic analysis. The compiler excludes their function bodies. A `reed` dependency contributes ordinary module implementations instead. The [loader](../../modules/project/resolve/src/io/dependencies.rs) reads UTF-8 files and scans directories recursively for `.reed`. Only modules can be shared this way. They use the consumer's SDK declarations and SKSE setting. Module names remain case-sensitive, and duplicate module definitions conflict. The compiler can inline a helper or share a function within the consuming script. Only root scripts have their own PEX. A module dependency contributes no external runtime requirement.

PSC and PEX directories must be nonempty. Invalid declarations and duplicate script names within one directory input, compared without case sensitivity, are errors. PSC dependencies and declaration generation share directory scanning, decoding, and API extraction. Files and subdirectories inside directory inputs must be ordinary filesystem entries; links and special entry types are rejected.

## Script selection and runtime requirements

Script selection replaces whole scripts: later dependencies take precedence over earlier ones, and root project sources take precedence over all dependencies. Each dependency entry retains its position and provenance even when different aliases refer to the same carrier. Directory enumeration never sets priority.

The [resolved project](../../modules/project/resolve/src/io/project.rs) stores root positions and per-dependency selection counts alongside the ordered provider table. Planning iterates only root scripts. [Projection](../../modules/project/build/src/lib.rs) can share an entire selected API from a verified capture. For independently supplied bundles it checks the selected identities, and for partially selected bundles it retains carrier order.

[Editor inputs](../../modules/project/resolve/src/io/project/inputs.rs) index physical files within a disk snapshot. Each edited PSC directory has a lazy index from exact relative paths to declarations. A direct PSC dependency is decoded on demand for its manifest occurrence, since two entries can use different encodings for the same file. A targeted root refresh preserves dependency positions. Reloading dependency inputs replaces this cache.

Skyrim script providers and [artifact names](build-artifacts.md#output-ownership-and-recovery) use ASCII case-insensitive comparison. This applies even when Reed source references are case-sensitive. A PSC filename must match its `ScriptName`. In a Reed file the primary declaration supplies the script name. A root PSC and a Reed primary claiming the same Skyrim name are a conflict. An `impl` or `module` declaration never overrides a dependency. `folio tree` and `folio metadata` expose providers, selected sources, and external runtime requirements.

This provider order is Folio's project policy. The Skyrim reference compiler documents first-match selection in its import search path; that tool behavior does not override Folio's explicit manifest order. See [Reference compiler differences](../papyrus/runtime.md) for the distinction between source-language rules and tool workflows.

API visibility does not establish that a runtime implementation is installed. Folio neither downloads nor deploys dependencies and does not solve dependency versions.

## Local declaration repository

The user-level Folio home defaults to `.folio` in the user's home directory. Its `repo` subdirectory stores declarations. Set `FOLIO_HOME` to an absolute path to choose another location; the application fixes the location at the start of each operation.

```powershell
$env:FOLIO_HOME = 'D:\Folio'
```

A `repo` path uses `/` separators. It cannot contain an absolute path, drive letter, backslash, empty component, `.`, or `..`, and links must not allow it to escape `FOLIO_HOME/repo`. For example, `ck/1.6.1170.0` selects between:

```text
$FOLIO_HOME/repo/ck/1.6.1170.0.fdecl
$FOLIO_HOME/repo/ck/1.6.1170.0.json
```

If exactly one candidate exists, Folio uses it. If both exist, resolution reports ambiguity: specify the `.fdecl` or `.json` suffix in the manifest. An explicit suffix selects only that file. Candidate creation, deletion, and link target changes are input changes.

`folio declarations list` recursively lists decodable repository files with their provenance, profile, and script counts.

## Experimental PEX dependencies

The root project must explicitly enable direct PEX directory inputs:

```toml
[experimental]
pex-dependencies = true

[[dependencies]]
name = "compiled-mod"
kind = "pex"
path = "../CompiledMod/Scripts"
```

Folio reads Skyrim PEX 3.0 through 3.2 to extract scripts, inheritance, variables, properties, states, and callable members. PEX does not retain parameter defaults or distinguish whether a callable was originally a function or an event. The declaration model preserves these gaps as per-parameter `unknown` defaults and `unknown-callable` members.

Global functions and functions that never access a same-named field retain their parameter names. When both slots are used, the field keeps its saved name and Folio encodes the parameter as `::folio_arg<ordinal>_<name>`. The extractor recognizes this form only at the matching zero-based position and with a valid source identifier. PEX parameters with other non-identifier names, including earlier numeric-only slots, can be supplied by position.

Calls that supply every argument can be analyzed. Omitting an argument with an unknown default is an error even when `fill-missing-arguments` is enabled. A source declaration cannot override an inherited callable of unknown kind. These unknown facts survive JSON, binary declaration, and semantic input conversion. A declaration file's provenance label alone does not require the experimental option.

Automatic property storage is recognized by its Papyrus name even when a PEX string table uses separate indices for the same name. It has no separate variable in the extracted API. The extractor uses [external decoding](build-artifacts.md#external-pex) and validates the object references and accessor signatures used by the declaration model. Unsupported formats and incomplete declarations fail extraction. [Inconsistent debug mappings](build-artifacts.md#pex-debug-mappings) are reported separately and do not determine callable types. The standalone [PEX tools](tooling.md#pex-tools) can read archives without enabling this project dependency option. PEX and pregenerated declarations do not provide PSC definition locations on the consuming machine. Direct PSC dependencies can support navigation through the real source snapshot loaded for the operation.

## Declaration model

The declaration reader and writer share one schema, version 2, for JSON and binary input. JSON contains a format identifier, schema version, language/ABI profile, generation provenance, and scripts. Provenance does not determine package identity or runtime capability.

```json
{
  "format": "folio-declarations",
  "schema": 2,
  "profile": "papyrus-skyrim",
  "origin": { "source": "self-authored-api" },
  "scripts": [
    {
      "name": "Example",
      "documentation": "An example API.",
      "members": [
        {
          "name": "Run",
          "documentation": "Run the requested number of iterations.",
          "kind": "function",
          "return_type": "Int",
          "native": true,
          "parameters": [
            { "name": "count", "ty": "Int", "default": { "kind": "literal", "value": "1" } }
          ]
        }
      ]
    }
  ]
}
```

`origin.source` is a portable descriptive label. The source generator also writes `input_digest`, covering sorted relative input paths and decoded source text. Script records can include inheritance, native status, flags, imports, states, members, and relative source locations. Those locations record generation history; consumers must not treat them as navigable paths on their machine. The semantic layer resolves type names.

Schema 2 supports optional `documentation` for scripts, states, and members. PSC extraction accepts `{ ... }` documentation immediately after script, property, and function headers; event documentation is a Folio extension. Source state, variable, inline, and statement documentation is rejected. Carrier state documentation remains representable. PEX extraction preserves existing script, property, and callable documentation strings. It does not invent documentation for states or variables, callable kinds, or parameter defaults.

Documentation is excluded from semantic API identity. The selected declaration profile determines type spelling and array shape for fields, properties, results and parameters. Names from an external carrier retain their spelling. The project resolves nominal types against the selected scripts.

Member variants retain facts appropriate to `function`, `event`, `unknown-callable`, `property`, or `variable`. Omitting a function's `return_type` means it returns no value. Property `access` is `auto`, `auto-read-only`, or `manual` with `readable` and `writable` fields. Parameter defaults are `required`, `literal` with Papyrus literal text, or `unknown`. An omitted `default` means `required`. Parameter order is semantically significant. Literal defaults may precede required parameters; carriers preserve each parameter's order and default status without supplying new defaults or requiring a schema change.

PSC extraction shares pure declaration validation with source analysis: malformed headers, invalid property/accessor forms, modifier sites, and invalid literal initializers/defaults are errors. A nonliteral initializer is never silently omitted. Callable body analysis remains excluded. Carrier validation checks structural facts; semantic consumption checks literal value/type compatibility without inventing unknown PEX facts. Reopened source states currently merge into one API state; CK acceptance of that extension remains unverified.

The current declaration model's `native` flag identifies an implementation supplied by the runtime. It does not encode whether a call is latent, synchronized with a game frame, or permitted in a particular runtime context. Names and the `native` flag alone cannot establish these properties. The [engine reference](../papyrus/runtime.md) records them separately; newer dialect constructs such as custom events, structs, access modifiers, and guards also require their own supported semantic representation before their declarations can be consumed as such.

### Reference contracts for Reed

A selected SDK can provide optional `nullability` on a top-level function or event member. For example, a global function with an `Actor` parameter named `actor` and an `Actor[]` result could carry the following field.

```json
{
  "nullability": {
    "source": "Vendor API reference, GetActors",
    "version": "2.1",
    "parameters": { "actor": { "nullable": false } },
    "result": { "nullable": false, "element_nullable": false }
  }
}
```

Use these annotations only for a verified contract. Both `source` and `version` must identify the evidence. Parameter names use exact spelling. `nullable` describes an object or array reference. `element_nullable` describes object slots in an array and can be given independently. A parameter that defaults to `None` must allow it. The declaration reader checks shape and consistency. It cannot verify a vendor's promises.

Reed checks arguments at calls to the selected member. A guaranteed result can be used directly on a global or `parent` call. Dynamic dispatch still allows an absent result. Inherited implementation parameters keep accepting absent references. Element guarantees appear in hover, while a read from a mutable object array still allows an empty slot. Unannotated references keep the conservative default. The annotations do not change Papyrus calls or add runtime checks.

## Declaration encoding

JSON and binary `.fdecl` use the same model and validator. Decoding identifies the encoding by contents. [PSC generation](../../modules/tooling/declarations/src/lib.rs) reuses one declaration list for header checks and extraction. The complete bundle is checked after reopened state blocks have been merged. [ValidatedBundle](../../modules/formats/declarations/src/lib.rs) retains that result through encoding and cache writes. Decoded files, local cache payloads and editable models each require their own validation.

The binary payload uses MessagePack arrays with fixed field positions and numeric tags, compressed with raw DEFLATE. A 60-byte header precedes the complete compressed stream:

| Field | Size and encoding |
| --- | --- |
| Magic | 8 bytes: `FOLDECL\0` |
| Schema | Little-endian `u32` |
| Uncompressed length | Little-endian `u64` |
| Compressed length | Little-endian `u64` |
| Payload digest | 32-byte BLAKE3 of the uncompressed payload |

The decoder checks lengths, the digest, complete stream consumption, structure, and tags; it rejects unknown tags and trailing data. Both the carrier and decompressed data are limited to 128 MiB, individual strings to 1 MiB, containers to 100,000 entries, and nesting to 64 levels. The decoder also limits the total number of values.

Array ordering and tag definitions belong to `modules/formats/declarations`. Rust memory layout is not the file protocol.

Script and state arrays end with their documentation fields. A member has nine fields through documentation, followed by an optional reference contract. The tenth field is `[source, version, result_or_nil, [[parameter, reference], ...]]`. A reference stores `[nullable_or_nil, element_nullable_or_nil]`. The binary reader enforces the declared tuple shapes and validates the decoded model.

## Generating declarations

Generation takes an explicit source directory, provenance label, and destination. Encoding defaults to UTF-8 and output to binary. Select exactly one destination: `--repo` for a repository logical path or `--output` for a filesystem path. Generation refuses to overwrite an existing file and publishes a complete file after rechecking the source snapshot.

```powershell
folio declarations generate --source-root '<CK PSC directory>' --source ck/1.6.1170.0 --encoding windows1252 --repo ck/1.6.1170.0
folio declarations generate --source-root '<SKSE PSC directory>' --source skse/2.2.8 --repo skse/2.2.8
folio declarations generate --source-root '<your PSC directory>' --source my-api --format json --output my-api.json
```

Generate CK and SKSE APIs separately and select each explicitly in the project manifest. Users with the relevant tools and script sources can generate declarations in their own local repository. Source code and derived declarations remain subject to the source's use and distribution terms. Retain actual tool versions and input digests in generation provenance; the repository path expresses the version label chosen by the user.

Inputs form a consistent snapshot for each operation. Semantic build fingerprints and physical file snapshots have separate roles; see [Builds and artifacts](build-artifacts.md).
