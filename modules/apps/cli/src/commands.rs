//! Command coordination over shared project services.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicBool,
};

use clap::CommandFactory;
use folio_build::{
    ProjectAnalysis, ProjectSnapshot,
    check::check_target,
    execute::{self, BuildError},
    output,
};
use folio_diagnostics::Severity;
use folio_format::format_document;
use folio_lint::{LintConfig, lint_script};
use folio_papyrus::PapyrusDialect;
use folio_profiles::SourceLanguage;
use folio_project_resolve::{
    ResolvedProject,
    io::{discover, editor_manifest, load_root_sources, manifest_dialect},
    load_and_resolve,
};
use tracing::info;
use tracing_subscriber::EnvFilter;

use super::{
    Cli, CliError, DeclarationOutputFormat, DeclarationsCommand, LogFormat, OutputFormat,
    ProjectCommand, SourceEncoding,
    reporting::{
        CheckReport, TreeView, print_build, print_check, print_metadata, print_success, print_tree,
        write_build_json, write_json,
    },
    scaffold::{create_project, scaffold},
};

mod formatting;

/// Computes every candidate before a write, so invalid syntax never causes partial formatting.
fn run_fmt(
    output: &mut impl Write,
    cwd: &Path,
    manifest: Option<&Path>,
    write: bool,
) -> Result<ExitCode, CliError> {
    let roots = load_root_sources(cwd, manifest).map_err(CliError::Project)?;
    let mut changes = Vec::new();
    let mut invalid = false;
    for source in roots.inputs {
        match format_document(&source.text, source.language(roots.dialect)) {
            Ok(candidate) if candidate != source.text.as_ref() => {
                let bom = roots.with_bom.contains(&source.canonical_path);
                changes.push(formatting::Change::new(
                    source.canonical_path,
                    source.text,
                    candidate,
                    bom,
                ));
            },
            Ok(_) => {},
            Err(error) => {
                invalid = true;
                if let Some(offset) = error.syntax_offset() {
                    writeln!(
                        output,
                        "cannot format {} at byte {offset}: invalid syntax",
                        source.display_path
                    )
                } else {
                    writeln!(output, "cannot safely format {}", source.display_path)
                }
                .map_err(CliError::Output)?;
            },
        }
    }
    tracing::info!(
        changed = changes.len(),
        invalid,
        write,
        "formatting candidates computed"
    );
    if invalid {
        return Ok(ExitCode::from(2));
    }
    if write {
        // Verify the whole batch against the loaded revision before touching any source.
        for change in &changes {
            change.preflight()?;
        }
        for change in &changes {
            let path = change.path();
            change.install()?;
            tracing::info!(path = %path.display(), "formatted source written");
            writeln!(output, "formatted {}", path.display()).map_err(CliError::Output)?;
        }
        Ok(ExitCode::SUCCESS)
    } else {
        for change in &changes {
            let path = change.path();
            writeln!(output, "needs formatting: {}", path.display()).map_err(CliError::Output)?;
        }
        Ok(if changes.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(2)
        })
    }
}

/// Delegate source decoding and publication to the shared project I/O boundary.
fn run_declarations_generate(
    source_root: &Path,
    source: &str,
    dialect: PapyrusDialect,
    encoding: SourceEncoding,
    output: Option<&Path>,
    repo: Option<&str>,
    format: DeclarationOutputFormat,
) -> Result<(usize, PathBuf), CliError> {
    use folio_project_resolve::io::{FolioHome, generate_psc_directory, publish_declaration};
    let encoding = match encoding {
        SourceEncoding::Utf8 => folio_project_model::SourceEncoding::Utf8,
        SourceEncoding::Windows1252 => folio_project_model::SourceEncoding::Windows1252,
    };
    let format = format.into();
    let (path, home) = match (output, repo) {
        (Some(path), None) => (path.to_owned(), None),
        (None, Some(key)) => {
            let home = FolioHome::from_env().map_err(CliError::Project)?;
            let path = home.repo_output(key, format).map_err(CliError::Project)?;
            (path, Some(home))
        },
        _ => {
            return Err(CliError::Declarations(
                "choose exactly one of --output or --repo".into(),
            ));
        },
    };
    let bundle = generate_psc_directory(source_root, source, dialect, encoding)
        .map_err(CliError::Project)?;
    let bytes = bundle
        .encode(format)
        .map_err(|error| CliError::Declarations(error.to_string()))?;
    let path = if let (Some(home), Some(key)) = (home, repo) {
        home.publish_repo(key, &bytes, format)
            .map_err(CliError::Project)?
    } else {
        publish_declaration(&path, &bytes).map_err(CliError::Project)?;
        path
    };
    info!(source, scripts = bundle.scripts.len(), bytes = bytes.len(), output = %path.display(), "declarations published");
    Ok((bundle.scripts.len(), path))
}

pub(super) fn run(cli: Cli) -> Result<ExitCode, CliError> {
    let filter = EnvFilter::try_new(&cli.log_filter)
        .map_err(|error| CliError::InvalidLogFilter(error.to_string()))?;
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match cli.log_format {
        LogFormat::Text => subscriber
            .try_init()
            .map_err(|error| CliError::LoggingSetup(error.to_string()))?,
        LogFormat::Json => subscriber
            .json()
            .try_init()
            .map_err(|error| CliError::LoggingSetup(error.to_string()))?,
    }
    info!(phase = "cli.start", "CLI invocation started");
    if matches!(cli.command.as_ref(), Some(ProjectCommand::Lsp)) {
        folio_lsp::serve_stdio(cli.manifest_path.as_deref())
            .map_err(|error| CliError::Lsp(error.to_string()))?;
        info!(phase = "cli.complete", "LSP session completed");
        return Ok(ExitCode::SUCCESS);
    }
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let result = run_command(&mut output, cli.command, cli.manifest_path.as_deref())?;
    output.flush().map_err(CliError::Output)?;
    info!(phase = "cli.complete", "CLI invocation completed");
    Ok(result)
}

/// Dispatch commands that can be handled without loading a Papyrus project.
fn run_command(
    output: &mut impl Write,
    command: Option<ProjectCommand>,
    manifest: Option<&Path>,
) -> Result<ExitCode, CliError> {
    let mut result = ExitCode::SUCCESS;
    match command {
        None => {
            Cli::command().write_help(output).map_err(CliError::Help)?;
            writeln!(output).map_err(CliError::Output)?;
        },
        Some(ProjectCommand::Init { name }) => {
            let cwd = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
            create_project(&cwd, name.as_deref())?;
            writeln!(output, "created {}", cwd.display()).map_err(CliError::Output)?;
        },
        Some(ProjectCommand::New { name, path }) => {
            scaffold(&name)?;
            let cwd = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
            let directory = path.unwrap_or_else(|| cwd.join(&name));
            fs::create_dir(&directory).map_err(|cause| {
                CliError::ProjectCreation(format!("create {}: {cause}", directory.display()))
            })?;
            create_project(&directory, Some(&name))?;
            writeln!(output, "created {}", directory.display()).map_err(CliError::Output)?;
        },
        Some(ProjectCommand::Pex(args)) => {
            result = super::pex::run(output, *args, manifest)?;
        },
        Some(ProjectCommand::Fmt { check: _, write }) => {
            let cwd = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
            result = run_fmt(output, &cwd, manifest, write)?;
        },
        Some(ProjectCommand::Declarations { command }) => {
            run_declarations(output, command, manifest)?;
        },
        Some(ProjectCommand::Verify { format }) => {
            let cwd = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
            let path = discover(&cwd, manifest).map_err(CliError::Project)?;
            editor_manifest(&path).map_err(CliError::Project)?;
            let root = path.parent().ok_or_else(|| {
                CliError::ProjectCreation("manifest has no parent directory".into())
            })?;
            result = verify_project(output, root, format)?;
        },
        Some(command) => {
            result = run_project(output, &command, manifest)?;
        },
    }
    Ok(result)
}

/// Generate declarations or enumerate the selected local repository.
fn run_declarations(
    output: &mut impl Write,
    command: DeclarationsCommand,
    manifest: Option<&Path>,
) -> Result<(), CliError> {
    match command {
        DeclarationsCommand::Generate {
            source_root,
            source,
            encoding,
            output: path,
            repo,
            format,
        } => {
            // Generation may be creating one of the project's own missing dependencies.
            let dialect = manifest
                .map(manifest_dialect)
                .transpose()
                .map_err(CliError::Project)?
                .unwrap_or_default();
            let (count, path) = run_declarations_generate(
                &source_root,
                &source,
                dialect,
                encoding,
                path.as_deref(),
                repo.as_deref(),
                format,
            )?;
            writeln!(
                output,
                "generated {count} script declarations -> {}",
                path.display()
            )
            .map_err(CliError::Output)?;
        },
        DeclarationsCommand::List => {
            let home =
                folio_project_resolve::io::FolioHome::from_env().map_err(CliError::Project)?;
            for entry in home.list_repo().map_err(CliError::Project)? {
                writeln!(
                    output,
                    "{} [{}; {} scripts; {}]",
                    entry.key, entry.profile, entry.scripts, entry.source
                )
                .map_err(CliError::Output)?;
            }
        },
    }
    Ok(())
}

/// Load project context once before dispatching shared-service operations.
fn run_project(
    output: &mut impl Write,
    command: &ProjectCommand,
    manifest: Option<&Path>,
) -> Result<ExitCode, CliError> {
    let mut result = ExitCode::SUCCESS;
    let cwd = std::env::current_dir().map_err(CliError::CurrentDirectory)?;
    let project = load_and_resolve(&cwd, manifest).map_err(CliError::Project)?;
    let metadata = project.metadata();
    let snapshot = || {
        ProjectAnalysis::new()
            .sync_project(&project)
            .map_err(CliError::Analysis)
    };
    match command {
        ProjectCommand::Lsp => unreachable!("handled before locking stdout"),
        ProjectCommand::Init { .. }
        | ProjectCommand::Pex(_)
        | ProjectCommand::New { .. }
        | ProjectCommand::Declarations { .. }
        | ProjectCommand::Verify { .. }
        | ProjectCommand::Fmt { .. } => {
            unreachable!("handled before project loading")
        },
        ProjectCommand::Check { format } => {
            result = check_project(output, &snapshot()?, *format)?;
        },
        ProjectCommand::Lint { format } => {
            result = lint_project(output, &snapshot()?, *format)?;
        },
        ProjectCommand::Build { format } => {
            result = build_project(output, &project, *format)?;
        },
        ProjectCommand::Metadata {
            format: OutputFormat::Json,
        } => write_json(output, metadata)?,
        ProjectCommand::Metadata {
            format: OutputFormat::Text,
        } => print_metadata(output, metadata)?,
        ProjectCommand::Tree {
            format: OutputFormat::Json,
        } => write_json(output, &TreeView::from(metadata))?,
        ProjectCommand::Tree {
            format: OutputFormat::Text,
        } => print_tree(output, metadata)?,
    }
    Ok(result)
}

/// Check and build use the same semantic and target legality decisions.
fn check_project(
    output: &mut impl Write,
    snapshot: &ProjectSnapshot,
    format: OutputFormat,
) -> Result<ExitCode, CliError> {
    let diagnostics = check_target(snapshot, &|| false).map_err(CliError::Build)?;
    report_diagnostics(output, snapshot, format, "check", &diagnostics)
}

/// Papyrus lint rules apply only to PSC bodies in the shared semantic view.
fn lint_project(
    output: &mut impl Write,
    snapshot: &ProjectSnapshot,
    format: OutputFormat,
) -> Result<ExitCode, CliError> {
    let rules = &snapshot.project().loaded().root.manifest.lint_rules;
    let config =
        LintConfig::from_rules(rules).map_err(|error| CliError::Lint(error.to_string()))?;
    let view = snapshot.view();
    let diagnostics = view
        .analysis
        .file_ids()
        .filter(|&file| {
            matches!(
                view.analysis.language(file),
                Some(SourceLanguage::Papyrus(_))
            )
        })
        .filter_map(|file| view.analysis.hir(file))
        .flat_map(|script| lint_script(&script, &config))
        .collect::<Vec<_>>();
    info!(diagnostics = diagnostics.len(), "project lint completed");
    report_diagnostics(output, snapshot, format, "lint", &diagnostics)
}

fn report_diagnostics(
    output: &mut impl Write,
    snapshot: &ProjectSnapshot,
    format: OutputFormat,
    command: &str,
    diagnostics: &[folio_diagnostics::Diagnostic],
) -> Result<ExitCode, CliError> {
    let report = CheckReport::new(snapshot, diagnostics);
    match format {
        OutputFormat::Json => write_json(output, &report)?,
        OutputFormat::Text => print_check(output, &report, command)?,
    }
    Ok(
        if diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error)
        {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        },
    )
}

/// Execute the build operation using resolved project inputs.
fn build_project(
    output: &mut impl Write,
    project: &ResolvedProject,
    format: OutputFormat,
) -> Result<ExitCode, CliError> {
    let mut result = ExitCode::SUCCESS;
    let exe = std::env::current_exe().map_err(|cause| {
        CliError::ProjectCreation(format!("locate compiler executable: {cause}"))
    })?;
    let executable_bytes = fs::read(&exe).map_err(|cause| {
        CliError::ProjectCreation(format!(
            "read compiler executable {}: {cause}",
            exe.display()
        ))
    })?;
    let compiler_identity = blake3::hash(&executable_bytes).to_hex().to_string();
    let cancellation = AtomicBool::new(false);
    match execute::build_project(project, &compiler_identity, &cancellation) {
        Ok(outcome) => {
            let report = outcome
                .diagnostics
                .as_ref()
                .map(|d| CheckReport::new(&d.snapshot, &d.issues));
            match format {
                OutputFormat::Json => {
                    write_build_json(output, &outcome, report.as_ref())?;
                },
                OutputFormat::Text => {
                    if let Some(report) = report {
                        print_check(output, &report, "build")?;
                    }
                    print_build(output, &outcome)?;
                },
            }
        },
        Err(BuildError::Diagnostics(issues)) => {
            let report = CheckReport::new(&issues.snapshot, &issues.issues);
            match format {
                OutputFormat::Json => write_json(output, &report)?,
                OutputFormat::Text => print_check(output, &report, "check")?,
            }
            result = ExitCode::from(2);
        },
        Err(cause) => return Err(CliError::Build(cause)),
    }
    Ok(result)
}

/// Verify the last successful generation and every published artifact.
fn verify_project(
    output: &mut impl Write,
    root: &Path,
    format: OutputFormat,
) -> Result<ExitCode, CliError> {
    let result = ExitCode::SUCCESS;
    let build_root = output::existing_build_root(root)
        .map_err(CliError::ManagedOutput)?
        .ok_or_else(|| CliError::ProjectCreation("no successful build is recorded".into()))?;
    let _guard =
        output::BuildLock::for_verification(&build_root).map_err(CliError::ManagedOutput)?;
    let success = match output::read_index(&build_root).map_err(CliError::ManagedOutput)? {
        output::IndexRead::Missing => {
            return Err(CliError::ProjectCreation(
                "no successful build is recorded".into(),
            ));
        },
        output::IndexRead::Incomplete(_) => {
            return Err(CliError::ProjectCreation(
                "internal generation is missing or damaged, run folio build to regenerate it"
                    .into(),
            ));
        },
        output::IndexRead::Complete(record) => record,
    };
    if !output::verify_published(root, &success).map_err(CliError::ManagedOutput)? {
        return Err(CliError::ProjectCreation(
            "published output is missing or modified".into(),
        ));
    }
    match format {
        OutputFormat::Json => write_json(output, &success)?,
        OutputFormat::Text => print_success(output, &success)?,
    }
    Ok(result)
}
