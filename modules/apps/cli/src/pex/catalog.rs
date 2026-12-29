//! Explicit sources of declaration evidence. Never infer a winning mod order.
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use clap::Args;
use folio_declaration_tools::{GenerationOptions, SourceInput, generate, project_pex_object};
use folio_format_declarations::Script;
use folio_format_pex::PexFile;
use folio_papyrus::PapyrusDialect;
use folio_pex_tools::{
    decompile::Declarations,
    input::{self, InputKind},
};

use super::{CliError, Failure, Record, Reports};

#[derive(Debug, Args)]
pub(super) struct Context {
    /// Add evidence from a PSC, declaration bundle, PEX, BSA or PEX directory. Repeatable.
    #[arg(long, value_name = "PATH")]
    resolve: Vec<PathBuf>,
    /// Also read the selected declarations of the current project (implied by --manifest-path).
    #[arg(long)]
    project: bool,
}

#[derive(Default)]
pub(super) struct Catalog {
    pub(super) scripts: Vec<(String, Script)>,
}

impl Catalog {
    pub(super) fn declarations(&self) -> Declarations<'_> {
        let mut scripts = BTreeMap::new();
        for (_, script) in &self.scripts {
            scripts
                .entry(script.name.to_ascii_lowercase())
                .and_modify(|entry| *entry = None)
                .or_insert(Some(script));
        }
        scripts.into_values().flatten().collect()
    }

    fn source(&mut self, path: &Path, text: &str, dialect: PapyrusDialect) -> Result<(), Failure> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Failure::invalid("expected a PSC filename"))?;
        let bundle = generate(
            GenerationOptions {
                source: "pex-context",
                dialect,
            },
            &[SourceInput {
                path: name,
                text: text.trim_start_matches('\u{feff}'),
            }],
        )
        .map_err(|e| Failure::invalid(e.to_string()))?;
        self.scripts.extend(
            bundle
                .scripts
                .into_iter()
                .map(|script| (path.display().to_string(), script)),
        );
        Ok(())
    }

    fn project(&mut self, manifest: Option<&Path>) -> Result<(), Failure> {
        let cwd = std::env::current_dir().map_err(|e| Failure::io(e.to_string()))?;
        let project = folio_project_resolve::load_and_resolve(&cwd, manifest)
            .map_err(|e| Failure::invalid(CliError::Project(e).to_string()))?;
        let selected =
            folio_build::selected_inputs(&project).map_err(|e| Failure::invalid(e.to_string()))?;
        for bundle in selected.declarations {
            self.scripts.extend(
                bundle
                    .scripts
                    .iter()
                    .map(|script| (bundle.origin.source.clone(), script.clone())),
            );
        }
        for source in selected.sources {
            self.source(&source.canonical_path, &source.text, source.dialect)?;
        }
        Ok(())
    }

    fn explicit(&mut self, path: &Path) -> Result<(), Failure> {
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("psc"))
        {
            let text = fs::read_to_string(path).map_err(|e| Failure::io(e.to_string()))?;
            return self.source(path, &text, PapyrusDialect::Skyrim);
        }
        let bytes = fs::read(path).map_err(|e| Failure::io(e.to_string()))?;
        let bundle = folio_format_declarations::decode(&bytes)
            .map_err(|e| Failure::invalid(e.to_string()))?;
        self.scripts.extend(
            bundle
                .scripts
                .into_iter()
                .map(|script| (path.display().to_string(), script)),
        );
        Ok(())
    }
}

impl Context {
    pub(super) fn supplied(&self, manifest: Option<&Path>) -> bool {
        manifest.is_some() || self.project || !self.resolve.is_empty()
    }

    pub(super) fn load(
        &self,
        reports: &mut Reports<'_, impl Write>,
        manifest: Option<&Path>,
    ) -> Result<Catalog, CliError> {
        let mut catalog = Catalog::default();
        if (self.project || manifest.is_some())
            && let Err(e) = catalog.project(manifest)
        {
            reports.issue(manifest.unwrap_or(Path::new("folio.toml")), e)?;
        }
        for path in &self.resolve {
            if !path.is_dir()
                && path.extension().is_some_and(|e| {
                    ["psc", "fdecl", "json"]
                        .iter()
                        .any(|name| e.eq_ignore_ascii_case(name))
                })
            {
                if let Err(e) = catalog.explicit(path) {
                    reports.issue(path, e)?;
                }
                continue;
            }
            let inventory = input::discover(std::slice::from_ref(path), InputKind::Pex, None, None);
            reports.discover(&inventory)?;
            for input in inventory.inputs {
                let mut row = Record::from_input(&input);
                match input.read().map_err(Failure::from).and_then(|bytes| {
                    PexFile::read_external(&bytes).map_err(|e| Failure::invalid(e.to_string()))
                }) {
                    Ok(file) => {
                        for object in &file.objects {
                            match project_pex_object(&file, object) {
                                Ok(script) => catalog.scripts.push((input.label(), script)),
                                Err(e) => row.failed(Failure::invalid(e.to_string())),
                            }
                        }
                    },
                    Err(e) => row.failed(e),
                }
                if !row.errors.is_empty() {
                    reports.push(&row)?;
                }
            }
        }
        Ok(catalog)
    }
}
