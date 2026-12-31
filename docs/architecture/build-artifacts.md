# Builds and artifacts

`folio check` performs semantic and target feasibility checks on a resolved project without writing PEX. `folio build` also generates the final PEX layout, encodes it, and publishes root project artifacts to `paths.output`. Some string table, instruction count, and debug line limits can only be determined during final encoding. Target planning includes Skyrim IR validation before encoding.

## Build flow

1. Load and verify the manifest, local dependencies, declarations and root sources. Select script providers.
2. Check whether the last successful generation can be reused with the current inputs and published files.
3. When validation is needed, project the loaded text into a consistent analysis view and check names, types, and target requirements.
4. Lower selected root scripts through MIR to validated Skyrim IR. Reuse verified PEX or encode it from the validated scripts.
5. Stage complete artifacts in an internal generation and recheck the input snapshot.
6. Check output ownership and digests, publish files, and update the latest successful build index.

The root package name, package version and target identify a build unit. Files, declarations, and functions may be internal units of computation, but every build has project context. Dependencies contribute API declarations without producing deployable code. Build tasks run in a deterministic order.

With [experimental Reed sources](project-model.md#experimental-reed-sources) enabled, a single script may have several source files, and a single file may contain several scripts. The [target checker](../../modules/project/build/src/check.rs) fetches the analyzed script by its selected name. Its editor cache keeps each script's diagnostics separately and reuses them only for unchanged semantic results under the same compilation settings. An error in an `impl` blocks lowering of its owner. An error that cannot be attributed to one owner invalidates affected files. Any error prevents publication.

## Semantic fingerprints and caches

Salsa reuses queries within a process; the disk cache reuses artifacts across processes. These caches are independent.

Disk fingerprints cover compiler identity, root source text, normalized APIs of selected declarations, dependency entry order and provider selection, target rules, user flags, and settings that affect output. Parameter defaults and unknown API facts are part of the declaration API digest.

A fully selected dependency from a verified capture supplies its original normalized API digest. If any scripts are shadowed, only the selected subset contributes. A mutable input record cannot establish that its digest still matches its declarations. The [declaration digest](../../modules/formats/declarations/src/lib.rs) sorts references to the selected scripts and streams canonical JSON into the hash one normalized script at a time. Documentation and generation locations stay outside this representation.

The [command fingerprint](../../modules/project/build/src/fingerprint.rs) includes the Reed and SKSE switches, the target ABI and limits, PEX game ID and write version, and structured feature selections in script-key order. Omitted settings and their explicit defaults have the same semantic identity. Each selection carries the operation, selected representation, final script key, portable source path and byte range. Internal file numbers, diagnostic text and Rust debug formatting are outside this identity. The full text of every `impl`, local module, shared module and enabled built-in module participates even when the file contributes no primary declaration. An edit to an inlined body therefore invalidates the build even when its signature is unchanged.

Configured user flags contribute their names, explicit or allocated bit indexes, and declaration scopes to semantic identity. Allocation is deterministic, reserves the standard Hidden/Conditional bits, and checks names, scopes, and bit conflicts before generation. Lowering carries the complete flag table in Skyrim IR alongside the masks. Skyrim IR validation checks for conflicting definitions and uses of undefined bits before the backend writes the table.

For a verified disk capture with no diagnostics, the generation and success index retain a `clean_decisions` digest. The [build executor](../../modules/project/build/src/execute.rs) combines this digest with the current semantic input digest and build plan. It can skip source projection, analysis and lowering only when the complete unit fingerprint and artifact provenance match. It still verifies the private generation, published files and physical inputs. A missing digest leaves output ownership intact and requires normal validation. Builds with warnings repeat validation so their reports keep current locations.

Provenance labels, historical source locations, declaration documentation, carrier encoding, semantically irrelevant script or member ordering, and absolute host paths are excluded from the API digest. Root source text still contributes in full. Invalidation remains conservative: one changed semantic input may rebuild the entire build instance. Corrupt cache entries or mismatched digests are discarded and rebuilt.

[Prepared PEX artifacts](../../modules/project/build/src/output.rs) pair immutable bytes with the digest calculated at emission or verified while reading the cache. Cache and generation writes reuse that digest. The generation and visible outputs are still checked from disk when determining whether a build can be published or reused.

## Physical snapshots and publication checks

The [loader](../../modules/project/resolve/src/io/scan.rs) shares physical bytes and directory listings within one collection. Each occurrence keeps its own declared path, encoding, ordering and extension filter. The initial load verifies the captured inputs once. Before publication or an unchanged result, the [disk check](../../modules/project/resolve/src/io/project.rs) verifies discovery, workspace paths, containment in the original Folio home, candidate existence, path resolutions, directory membership and exact bytes again. An unchanged, immutable capture retains its decoded text and provider choices. Editor buffers and caller-assembled projects require comparison with a fresh disk selection and its fingerprint.

Rewritten, added, or deleted files, retargeted links, or a newly ambiguous repository entry prevent publication of stale results. A reusable API digest does not prove that the original files are unchanged.

## Reproducible output

PEX timestamps are zero, user and machine names are empty, and source paths are relative to the owning package. Generation IDs do not enter PEX bytes. `build.debug-info` controls function and line mappings without changing runtime instructions.

Target planning rejects more than 127 local named states because the empty state occupies the remaining slot in the target's 128-state table. The PEX backend consumes the read-only `ValidatedScript` produced by lowering. Its standalone `emit` entry validates raw Skyrim IR first. Both paths check PEX layout and encoding limits. This local gate does not establish inherited state-count or engine-loading behavior.

The [PEX codec](../../modules/formats/pex/src/validation.rs) checks the mutable file model and computes each object's byte length during the same traversal. The writer borrows those objects with their checked lengths and emits directly into the output buffer. The reader validates binary bounds and the decoded structure independently.

Property layout reflects the analyzed storage contract. Mutable Auto properties serialize their backing variables; Variable-applicable metadata, including Conditional, is placed on that storage, while Property-applicable metadata remains on the property entry. AutoReadOnly serializes a literal getter without an ordinary backing variable. Parent-owned fields retain owner identities for validation and are not serialized as child variables.

Build reports retain diagnostics and cache decisions, including argument filling warnings when the build uses cached output.

## External PEX

The [reader](../../modules/formats/pex/src/reader.rs) recognizes the Skyrim game ID and PEX versions 3.0 through 3.2. `read_from_slice` checks generated artifacts. `read_external` accepts a complete external model with different encoding conventions. `inspect_bytes` additionally returns recoverable errors and physical instruction offsets. A known-width problem can leave later records readable. At an unknown instruction boundary the reader retains the confirmed prefix and resumes only at an independently usable object boundary. An unreadable header prevents further interpretation.

The [original layout](../../modules/formats/pex/src/layout.rs) records byte order, object size conventions, non-UTF-8 bytes, exceptional flags, Boolean representations and trailing data. [`write_preserving`](../../modules/formats/pex/src/writer.rs) retains these choices and checks that the edit is safe. Incomplete records, invalid indices and uncertain relocations prevent the affected output. The compiler uses strict `write_to_vec` validation for new artifacts.

[Normalization](../../modules/formats/pex/src/normalize.rs) is explicit. It rebuilds the table in reference order, omits unreferenced entries and merges identical encoded strings. Different byte sequences that display as the same string stay distinct. When adding UTF-8 text, [string interning](../../modules/formats/pex/src/model.rs) checks the current layout of matching entries. It appends a new entry if none has the requested bytes. All references, including debug records, are relocated. Opaque data that could contain a reference blocks normalization. See [assembly and recovery](tooling.md#editing-and-recovery) for the two listing formats.

## PEX branches

Generated artifacts and all writers require an integer offset as the last operand of `JMP`, `JMPT`, and `JMPF`. Offsets count instructions from the branch itself. For a function with `n` instructions, valid targets are `0..=n`. The position `n` denotes the function exit immediately after the final instruction. External inspection can report a malformed branch alongside the readable instructions. A write requires a valid target.

## PEX debug mappings

The Skyrim assembler can record a function under the empty state even when its source lines belong to a named state. The [reader](../../modules/formats/pex/src/reader.rs) preserves the original records and instructions. [Mapping checks](../../modules/formats/pex/src/validation.rs) compare the exact text of the object, state and function names along with the function kind. Duplicate string table entries with identical text are interchangeable. Getters and setters use the property name and the empty state. Multiple matching bodies leave the reference unresolved, even if one has the expected instruction count.

`folio pex info` and the other [PEX tools](tooling.md#pex-tools) report unresolved functions and nonempty line maps whose lengths differ from instruction counts. These warnings retain the object, state, function, kind, line count and any known instruction count. An unverified mapping supplies no source line for the instruction view.

The strict compiler writer rejects both mapping issues. Preserving an external file leaves unrelated mappings intact. An empty line map on a resolved function is valid for both reading and writing. Distributed SKSE 2.2.8 `Armor`, `Race`, and `GameData` use this form for generated `GetState` and `GotoState` helpers. The compiler-provided state methods have documentation but no source debug records.

Each PEX header names one source file. The [build](../../modules/project/build/src/execute.rs) records the file containing the primary declaration. With debug information enabled, the build shares the primary source's line index across all scripts emitted from it. The [backend](../../modules/backends/pex/src/lib.rs) records instruction lines for source functions whose blocks and instructions all originate in that file. It omits the function's debug record for a separate `impl` file or a body with cross-file instructions. Compiler diagnostics retain the original file identities.

## Output ownership and recovery

The output layout is flat. The [build plan](../../modules/project/build/src/plan.rs) preserves each selected root provider's spelling and uses the lowercase `.pex` extension. With the default output directory, `MyQuest.psc` produces `Scripts/MyQuest.pex` even if the header reads `ScriptName myquest`. A `Bundle.reed` file containing `script First {}` and `script Second {}` produces `Scripts/First.pex` and `Scripts/Second.pex`. Both artifacts record the same primary file. Supplementary `impl` fragments and compile-time modules produce no separate files. [Provider selection](project-model.md#script-selection-and-runtime-requirements) and duplicate detection compare script names without regard to ASCII case.

The project-local `.folio` directory holds caches, private generations, the publication guard and the [last successful index](../../modules/project/build/src/output/index.rs). A build holds the exclusive guard from reading the index through publication and cleanup. `folio verify` reads the manifest and holds a shared guard while checking the recorded generation and visible files. It skips source and dependency loading. Use `folio build` to establish whether the artifacts match the current sources and APIs.

A valid index records the previous output directory, root identity, artifact names and digests. Missing or damaged private copies require regeneration. The index still identifies which visible files Folio may replace. A malformed index stops publication until a valid index is restored or the old index and conflicting outputs have been set aside. A foreign file with matching bytes has no recorded owner. A modified owned file also blocks replacement.

[Publication](../../modules/project/build/src/output/publication.rs) checks each previously owned file once during preflight. It distinguishes spelling changes on a case-insensitive volume from distinct names on a case-sensitive volume. Unchanged files with the requested spelling stay in place. Missing outputs can be restored from a valid cache. A successful build removes obsolete owned outputs. Before installation it rejects any addition, replacement or removal inside a scanned PEX dependency, including obsolete files from a previous output directory. Recursive PEX inputs and the private `.folio/build` and `.folio/cache` trees must be disjoint so that staging and cleanup cannot change the input set.

Installation and restoration require hard links within each affected output volume. Folio probes support before moving any visible file, checks displaced files in adjacent staging directories and refuses to overwrite a concurrent save. If rollback encounters another version, it preserves the file and reports any recovery copy. The guard coordinates Folio processes. Other writers and process or machine crashes can still interrupt a multi-file publication.

[Retention](../../modules/project/build/src/output/retention.rs) removes failed staging attempts on ordinary errors and retires obsolete private generations after the new index succeeds. The cache keeps the latest eight entries by directory modification time, prioritizing the current success. Cleanup skips unrecognized files, links and unexpected directories. Abandoned entries without a trustworthy manifest can require manual recovery.

Builds write within the project's managed locations and never deploy automatically to a game directory. A [single-member patch](compiler.md#compiling-a-single-member) is saved under `.folio/patches/<digest>/Scripts/<object>.pex`. This output is separate from the build index, managed output directory and original archive.

Successful generation and artifact inspection do not establish compatibility with a running script instance or an existing save. Saved variables, properties, states, and execution stacks can retain earlier definitions or values. The [engine reference](../papyrus/runtime.md) describes the source-backed save and update behavior; Folio does not migrate game saves.

The absence of an AutoReadOnly backing variable is verified in emitted PEX data, not by loading a save in the engine. Conditional visibility, changed read-only values across save/reload, inherited state dispatch, Parent execution context, and nested lifecycle callbacks still require versioned CK/game verification recorded in the [roadmap](../planning/roadmap.md#papyrus-conformance).
