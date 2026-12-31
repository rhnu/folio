//! Project identities and resolved decisions, independent of file loading.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use folio_profiles::{PapyrusDialect, TargetProfile, UserFlag};
use serde::{Deserialize, Serialize};

/// Byte offsets in a named manifest or declaration carrier.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SourceSpan {
    pub source: String,
    pub start: usize,
    pub end: usize,
}

/// Root packages have versions; dependency aliases identify versionless API inputs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct PackageId {
    pub name: String,
    pub version: Option<String>,
    pub source: SourceId,
}

/// Paths are portable, relative identities supplied by the declaring manifest.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "source_kind", rename_all = "kebab-case")]
pub enum SourceId {
    Project,
    Dependency {
        index: usize,
        kind: DependencyKind,
        path: String,
        digest: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DependencyKind {
    Psc,
    Pex,
    Decl,
    Repo,
    /// Local UTF-8 Reed module sources compiled into their callers.
    Reed,
}

/// Decoding applies equally to direct PSC dependencies and declaration generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceEncoding {
    #[default]
    Utf8,
    Windows1252,
}

/// Compilation policies resolved once at the manifest boundary.
/// SDK visibility is determined separately by whole-script selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompilationContext {
    pub target: TargetProfile,
    /// Allocated bits and declaration scopes, in canonical order.
    pub user_flags: Vec<UserFlag>,
    pub fill_missing_arguments: bool,
    /// Enables implicit SKSE operations in Reed. Does not select SDK declarations.
    pub reed_skse: bool,
    /// Include function and line mappings in PEX without changing source semantics.
    pub debug_info: bool,
}

impl CompilationContext {
    pub const fn dialect(&self) -> PapyrusDialect { self.target.abi.papyrus_dialect() }
}

/// Opt-ins are independent of any language-specific settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Experimental {
    pub reed: bool,
    pub pex_dependencies: bool,
}

/// A parsed single-package manifest with field-level source positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub source: String,
    pub fields: BTreeMap<String, SourceSpan>,
    pub name: String,
    pub version: String,
    pub source_path: LocatedString,
    pub output_path: LocatedString,
    pub compilation: CompilationContext,
    pub experimental: Experimental,
    /// Rule ID to severity (off, info, warning, error) for project linting.
    pub lint_rules: BTreeMap<String, String>,
    pub dependencies: Vec<DependencySpec>,
}

impl Manifest {
    /// Root discovery and editor buffers share the same fixed source suffixes.
    /// Declaration dependencies use the format selected by their kind.
    pub fn includes_source(&self, path: &Path) -> bool {
        path.extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("psc")
                || (self.experimental.reed && ext.eq_ignore_ascii_case("reed"))
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocatedString {
    pub value: String,
    pub span: SourceSpan,
}

/// Dependencies supply declarations or local Reed modules. Only PSC accepts an encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DependencySpec {
    pub name: LocatedString,
    pub kind: DependencyKind,
    pub path: LocatedString,
    pub encoding: SourceEncoding,
}

/// One physical source can provide zero or more complete scripts. An implementation
/// fragment or compile-time module alone never shadows a dependency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFile {
    /// Portable path retaining the spelling used in diagnostics and artifacts.
    pub path: String,
    pub scripts: Vec<SourceScript>,
    pub reed: Option<ReedSource>,
}

/// Module dependencies may supply neither primary scripts nor implementations.
/// Retain the first offending span even when there is no primary script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReedSource {
    pub package_key: String,
    pub runtime_fragment: Option<std::ops::Range<usize>>,
}

/// A provider identified by its primary declaration or by the PSC filename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceScript {
    pub name: String,
    pub name_range: Option<std::ops::Range<usize>>,
}

impl SourceFile {
    /// PSC provider identity comes from the file, even while its header is being edited.
    pub fn papyrus(path: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reed: None,
            scripts: vec![SourceScript {
                name: name.into(),
                name_range: None,
            }],
        }
    }
}

/// Exported script identity and optional source span; signatures remain in the
/// declaration bundle retained by project/resolve for semantic projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredScript {
    pub name: String,
    pub location: DeclarationLocation,
}

/// Position inside a declaration carrier, with optional original source map.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeclarationLocation {
    pub carrier_path: String,
    pub script_name: String,
    pub source_path: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// All inputs to the pure resolver are supplied explicitly by the loading shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedRoot {
    pub source_key: String,
    pub source_id: SourceId,
    pub manifest: Manifest,
    pub source_files: Vec<SourceFile>,
}

/// The source of one dependency, independent of how its scripts are selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedDependency {
    pub source_key: String,
    pub source_id: SourceId,
    pub kind: DependencyKind,
    pub name: String,
    pub declared_path: String,
    pub canonical_path: PathBuf,
    pub declaration: SourceSpan,
    pub profile: String,
    /// Provider locations are immutable until this dependency is regenerated.
    pub scripts: Arc<[DeclaredScript]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DependencyEdge {
    pub from: PackageId,
    pub to: PackageId,
    pub kind: DependencyKind,
    pub declared_path: String,
    pub declaration: SourceSpan,
}

/// Providers are ordered from lowest to highest precedence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptProvider {
    pub script: String,
    pub package: PackageId,
    pub definition: Option<SourceSpan>,
    pub declaration: Option<DeclarationLocation>,
    pub source_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptSelection {
    pub script: String,
    pub selected: ScriptProvider,
    pub providers: Vec<ScriptProvider>,
    pub reason: SelectionReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionReason {
    SoleProvider,
    DependencyOrder,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ResolvedPackage {
    pub id: PackageId,
    pub source_root: Option<String>,
    pub source_files: Vec<String>,
    pub language: Option<String>,
    pub dialect: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExternalRequirement {
    pub package: PackageId,
    pub target: String,
    pub abi: String,
    pub reason: String,
}

/// Versioned, deterministic machine payload for `metadata --format json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Metadata {
    pub schema: u32,
    pub root: PackageId,
    pub target: String,
    pub fill_missing_arguments: bool,
    pub reed_skse: bool,
    pub debug_info: bool,
    pub source: String,
    pub output: String,
    pub user_flags: Vec<UserFlag>,
    pub packages: Vec<ResolvedPackage>,
    pub dependencies: Vec<DependencyEdge>,
    pub scripts: Vec<ScriptSelection>,
    pub external_requirements: Vec<ExternalRequirement>,
}
