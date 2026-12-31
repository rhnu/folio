//! Strict in-memory parsing of the single-package manifest format.

use std::{collections::BTreeMap, ops::Range};

use folio_profiles::{PapyrusDialect, TargetProfile, UserFlag};
use folio_project_model::{
    CompilationContext, DependencyKind, DependencySpec, Experimental, LocatedString, Manifest,
    SourceEncoding, SourceSpan,
};
use serde::{Deserialize, de};
use toml::Spanned;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestErrorKind {
    Toml(String),
    InvalidValue { field: String, reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestError {
    pub source: String,
    pub span: Option<Range<usize>>,
    pub kind: ManifestErrorKind,
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.source)?;
        if let Some(span) = &self.span {
            write!(f, ":{}..{}", span.start, span.end)?;
        }
        match &self.kind {
            ManifestErrorKind::Toml(reason) => write!(f, ": {reason}"),
            ManifestErrorKind::InvalidValue { field, reason } => {
                write!(f, ": invalid {field}: {reason}")
            },
        }
    }
}

impl std::error::Error for ManifestError {}

/// Serde structs also accept positional arrays. Require named TOML fields so
/// an array cannot enable a language or silently depend on field order.
#[derive(Default)]
struct Table<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Table<T> {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NamedFields<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for NamedFields<T> {
            type Value = Table<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a TOML table")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Table)
            }
        }

        deserializer.deserialize_map(NamedFields(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    package: Table<RawPackage>,
    #[serde(default)]
    paths: Table<RawPaths>,
    #[serde(default)]
    languages: Table<RawLanguages>,
    #[serde(default)]
    build: Table<RawBuild>,
    #[serde(default)]
    dependencies: Vec<Table<RawDependency>>,
    #[serde(default)]
    lint: Table<RawLint>,
    #[serde(default)]
    experimental: Table<RawExperimental>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawPackage {
    name: Spanned<String>,
    version: Spanned<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPaths {
    source: Option<Spanned<String>>,
    output: Option<Spanned<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawLanguages {
    papyrus: Table<RawPapyrus>,
    reed: Option<Spanned<Table<RawReed>>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawPapyrus {
    fill_missing_arguments: Option<Spanned<bool>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReed {
    skse: Option<Spanned<bool>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawUserFlag {
    Name(String),
    Definition(Table<UserFlag>),
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct RawBuild {
    target: Option<Spanned<String>>,
    debug_info: Option<Spanned<bool>>,
    user_flags: Vec<Spanned<RawUserFlag>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDependency {
    name: Spanned<String>,
    kind: Spanned<DependencyKind>,
    path: Spanned<String>,
    #[serde(default)]
    encoding: Option<Spanned<SourceEncoding>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct RawExperimental {
    pex_dependencies: Option<Spanned<bool>>,
    reed: Option<Spanned<bool>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLint {
    #[serde(default)]
    rules: BTreeMap<String, Spanned<String>>,
}

/// Parse a manifest from supplied text, preserving spans of every leaf field.
///
/// # Errors
/// Returns an error for malformed TOML, unknown fields, unsupported settings, or invalid manifest values.
pub fn parse(source: &str, input: &str) -> Result<Manifest, ManifestError> {
    let RawManifest {
        package: Table(package),
        paths: Table(paths),
        languages: Table(languages),
        build: Table(build),
        experimental: Table(switches),
        dependencies,
        lint: Table(lint),
    } = toml::from_str(input).map_err(|error: toml::de::Error| ManifestError {
        source: source.to_owned(),
        span: error.span(),
        kind: ManifestErrorKind::Toml(error.to_string()),
    })?;

    let mut fields = BTreeMap::new();
    for (field, value) in [
        ("package.name", &package.name),
        ("package.version", &package.version),
    ] {
        nonempty(source, field, value)?;
        fields.insert(field.into(), span(source, value.span()));
    }
    let source_path = path_setting(
        source,
        "paths.source",
        paths.source,
        "Source/Scripts",
        &mut fields,
    )?;
    let output_path = path_setting(source, "paths.output", paths.output, "Scripts", &mut fields)?;
    if paths_overlap(&source_path.value, &output_path.value) {
        let field = if fields.contains_key("paths.output") {
            "paths.output"
        } else {
            "paths.source"
        };
        return Err(invalid(
            source,
            field,
            "source and output paths must not overlap",
            fields.get(field).map(|span| span.start..span.end),
        ));
    }
    let experimental = Experimental {
        reed: boolean(
            source,
            "experimental.reed",
            switches.reed,
            false,
            &mut fields,
        ),
        pex_dependencies: boolean(
            source,
            "experimental.pex-dependencies",
            switches.pex_dependencies,
            false,
            &mut fields,
        ),
    };
    let reed = if let Some(table) = languages.reed {
        if !experimental.reed {
            return Err(invalid(
                source,
                "languages.reed",
                "requires experimental.reed = true",
                Some(table.span()),
            ));
        }
        fields.insert("languages.reed".into(), span(source, table.span()));
        table.into_inner().0
    } else {
        RawReed::default()
    };
    let compilation = compilation_settings(source, build, languages.papyrus.0, reed, &mut fields)?;
    let dependencies = parse_dependencies(source, dependencies, experimental.reed, &mut fields)?;
    let lint_rules = parse_lint_rules(source, lint.rules, &mut fields)?;
    Ok(Manifest {
        source: source.to_owned(),
        fields,
        name: package.name.into_inner(),
        version: package.version.into_inner(),
        source_path,
        output_path,
        compilation,
        experimental,
        lint_rules,
        dependencies,
    })
}

fn boolean(
    source: &str,
    field: &str,
    setting: Option<Spanned<bool>>,
    default: bool,
    fields: &mut BTreeMap<String, SourceSpan>,
) -> bool {
    let Some(value) = setting else { return default };
    fields.insert(field.into(), span(source, value.span()));
    value.into_inner()
}

/// A target supplies both the source dialect and the PEX flag capacity.
fn compilation_settings(
    source: &str,
    build: RawBuild,
    papyrus: RawPapyrus,
    reed: RawReed,
    fields: &mut BTreeMap<String, SourceSpan>,
) -> Result<CompilationContext, ManifestError> {
    let target = if let Some(value) = build.target {
        fields.insert("build.target".into(), span(source, value.span()));
        TargetProfile::from_name(value.get_ref()).ok_or_else(|| {
            invalid(
                source,
                "build.target",
                "unsupported build target",
                Some(value.span()),
            )
        })?
    } else {
        TargetProfile::skyrim_se()
    };
    Ok(CompilationContext {
        target,
        user_flags: parse_user_flags(
            source,
            build.user_flags,
            target.abi.papyrus_dialect(),
            target.max_user_flag_bit,
            fields,
        )?,
        fill_missing_arguments: boolean(
            source,
            "languages.papyrus.fill-missing-arguments",
            papyrus.fill_missing_arguments,
            false,
            fields,
        ),
        reed_skse: boolean(source, "languages.reed.skse", reed.skse, false, fields),
        debug_info: boolean(source, "build.debug-info", build.debug_info, true, fields),
    })
}

/// Resolve names, scopes, and bits together, preserving the original declaration span.
fn parse_user_flags(
    source: &str,
    values: Vec<Spanned<RawUserFlag>>,
    dialect: PapyrusDialect,
    maximum_bit: u8,
    fields: &mut BTreeMap<String, SourceSpan>,
) -> Result<Vec<UserFlag>, ManifestError> {
    let flags = values
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            let field = format!("build.user-flags[{index}]");
            fields.insert(field, span(source, value.span()));
            match value.into_inner() {
                RawUserFlag::Name(name) => UserFlag::from(name),
                RawUserFlag::Definition(Table(definition)) => definition,
            }
        })
        .collect::<Vec<_>>();
    dialect
        .resolve_user_flags(&flags, maximum_bit)
        .map_err(|error| {
            let field = format!("build.user-flags[{}]", error.index);
            let range = fields.get(&field).map(|span| span.start..span.end);
            invalid(source, &field, error.reason, range)
        })
}

/// Parse and validate manifest dependencies while preserving field spans.
fn parse_dependencies(
    source: &str,
    values: Vec<Table<RawDependency>>,
    reed: bool,
    fields: &mut BTreeMap<String, SourceSpan>,
) -> Result<Vec<DependencySpec>, ManifestError> {
    let mut dependency_names = std::collections::BTreeSet::new();
    let dependencies = values
        .into_iter()
        .enumerate()
        .map(|(index, Table(dep))| {
            let prefix = format!("dependencies[{index}]");
            nonempty(source, &format!("{prefix}.name"), &dep.name)?;
            relative(source, &format!("{prefix}.path"), &dep.path)?;
            if !dependency_names.insert(dep.name.get_ref().clone()) {
                return Err(invalid(
                    source,
                    &format!("{prefix}.name"),
                    "duplicate dependency alias",
                    Some(dep.name.span()),
                ));
            }
            if *dep.kind.get_ref() == DependencyKind::Reed && !reed {
                return Err(invalid(
                    source,
                    &format!("{prefix}.kind"),
                    "Reed module dependencies require experimental.reed = true",
                    Some(dep.kind.span()),
                ));
            }
            if *dep.kind.get_ref() == DependencyKind::Repo {
                validate_repo_key(dep.path.get_ref()).map_err(|reason| {
                    invalid(
                        source,
                        &format!("{prefix}.path"),
                        reason,
                        Some(dep.path.span()),
                    )
                })?;
            }
            if dep.encoding.is_some() && *dep.kind.get_ref() != DependencyKind::Psc {
                return Err(invalid(
                    source,
                    &format!("{prefix}.encoding"),
                    "encoding is only valid for PSC dependencies",
                    dep.encoding.as_ref().map(Spanned::span),
                ));
            }
            if let Some(value) = &dep.encoding {
                fields.insert(format!("{prefix}.encoding"), span(source, value.span()));
            }
            for (field, range) in [
                ("name", dep.name.span()),
                ("kind", dep.kind.span()),
                ("path", dep.path.span()),
            ] {
                fields.insert(format!("{prefix}.{field}"), span(source, range));
            }
            Ok(DependencySpec {
                name: located(source, dep.name),
                kind: dep.kind.into_inner(),
                path: located(source, dep.path),
                encoding: dep
                    .encoding
                    .map_or(SourceEncoding::Utf8, Spanned::into_inner),
            })
        })
        .collect::<Result<Vec<_>, ManifestError>>()?;
    Ok(dependencies)
}

/// Parse and validate manifest lint rules while preserving field spans.
fn parse_lint_rules(
    source: &str,
    values: BTreeMap<String, Spanned<String>>,
    fields: &mut BTreeMap<String, SourceSpan>,
) -> Result<BTreeMap<String, String>, ManifestError> {
    let lint_rules = values
        .into_iter()
        .map(|(rule, level)| {
            let field = format!("lint.rules.{rule}");
            if !matches!(
                level.get_ref().as_str(),
                "off" | "info" | "warning" | "error"
            ) {
                return Err(invalid(
                    source,
                    &field,
                    "expected off, info, warning, or error",
                    Some(level.span()),
                ));
            }
            fields.insert(field, span(source, level.span()));
            Ok((rule, level.into_inner()))
        })
        .collect::<Result<BTreeMap<_, _>, ManifestError>>()?;
    Ok(lint_rules)
}

fn span(source: &str, range: Range<usize>) -> SourceSpan {
    SourceSpan {
        source: source.to_owned(),
        start: range.start,
        end: range.end,
    }
}

fn located(source: &str, value: Spanned<String>) -> LocatedString {
    let range = value.span();
    LocatedString {
        value: value.into_inner(),
        span: span(source, range),
    }
}

fn nonempty(source: &str, field: &str, value: &Spanned<String>) -> Result<(), ManifestError> {
    if value.get_ref().trim().is_empty() {
        Err(invalid(
            source,
            field,
            "must not be empty",
            Some(value.span()),
        ))
    } else {
        Ok(())
    }
}

/// Dependencies can reach a sibling project, but cannot use an absolute host path.
fn relative(source: &str, field: &str, value: &Spanned<String>) -> Result<(), ManifestError> {
    nonempty(source, field, value)?;
    let path = value.get_ref();
    if std::path::Path::new(path).is_absolute()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.get(1..2) == Some(":")
    {
        return Err(invalid(
            source,
            field,
            "must be a relative path",
            Some(value.span()),
        ));
    }
    Ok(())
}

/// Workspace paths stay below their manifest and use portable separators.
fn path_setting(
    source: &str,
    field: &str,
    value: Option<Spanned<String>>,
    default: &str,
    fields: &mut BTreeMap<String, SourceSpan>,
) -> Result<LocatedString, ManifestError> {
    let Some(value) = value else {
        return Ok(LocatedString {
            value: default.into(),
            span: span(source, 0..0),
        });
    };
    if !safe_workspace_path(value.get_ref()) {
        return Err(invalid(
            source,
            field,
            "must be a portable workspace-relative path outside .folio",
            Some(value.span()),
        ));
    }
    fields.insert(field.into(), span(source, value.span()));
    Ok(located(source, value))
}

/// Manifests and persisted output selections use the same directory rules.
/// Each component is pushed separately during inspection, so a drive prefix
/// at any depth could reset the base path on Windows.
#[must_use]
pub fn safe_workspace_path(path: &str) -> bool {
    let mut parts = path.split('/');
    let valid = |part: &str| !part.is_empty() && !part.ends_with(['.', ' ']);
    !path.contains(['\\', ':'])
        && parts
            .next()
            .is_some_and(|first| valid(first) && !first.eq_ignore_ascii_case(".folio"))
        && parts.all(valid)
}

fn paths_overlap(source: &str, output: &str) -> bool {
    let source = source.to_ascii_lowercase();
    let output = output.to_ascii_lowercase();
    source == output
        || source.starts_with(&format!("{output}/"))
        || output.starts_with(&format!("{source}/"))
}

/// Repository keys use a portable, normalized path and never traverse parents.
///
/// # Errors
/// Returns an error if the key is empty, nonportable, reserved, or traverses parent directories.
pub fn validate_repo_key(key: &str) -> Result<(), &'static str> {
    if key.is_empty()
        || key.contains(['\\', ':', '*', '?', '<', '>', '|', '"'])
        || key.chars().any(char::is_control)
        || key.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(['.', ' '])
                || matches!(
                    part.split('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_uppercase()
                        .as_str(),
                    "CON"
                        | "PRN"
                        | "AUX"
                        | "NUL"
                        | "COM1"
                        | "COM2"
                        | "COM3"
                        | "COM4"
                        | "COM5"
                        | "COM6"
                        | "COM7"
                        | "COM8"
                        | "COM9"
                        | "LPT1"
                        | "LPT2"
                        | "LPT3"
                        | "LPT4"
                        | "LPT5"
                        | "LPT6"
                        | "LPT7"
                        | "LPT8"
                        | "LPT9"
                )
        })
    {
        Err("must be a normalized repository key using / without parent traversal")
    } else {
        Ok(())
    }
}

fn invalid(
    source: &str,
    field: &str,
    reason: impl Into<String>,
    span: Option<Range<usize>>,
) -> ManifestError {
    ManifestError {
        source: source.to_owned(),
        span,
        kind: ManifestErrorKind::InvalidValue {
            field: field.to_owned(),
            reason: reason.into(),
        },
    }
}

#[cfg(test)]
mod tests;
