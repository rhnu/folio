//! A single cancellable project worker owns disk caches and the mutable analysis host.
use std::sync::mpsc::{self, Receiver, Sender};

use folio_build::ProjectAnalysis;
use folio_diagnostics::Diagnostic;
use folio_ide::{PositionEncoding, Range};
use folio_papyrus::PapyrusDialect;
use folio_project_resolve::{
    ResolvedProject,
    io::{LoadCache, LoadError, LoadProgress, MANIFEST_FILE, WatchPlan},
};
use folio_source::TextRange;

use super::{
    Arc, AtomicU64, BTreeMap, FolioHome, Instant, LspError, Ordering, PathBuf,
    project::EditorProject,
};

mod checks;

pub(super) struct Job {
    pub generation: u64,
    pub disk_epoch: u64,
    pub paths: std::collections::BTreeSet<PathBuf>,
    pub previous: Option<EditorProject>,
    pub outlines: super::symbols::Cache,
    pub overlays: BTreeMap<PathBuf, Arc<str>>,
}

pub(super) struct Prepared {
    pub project: EditorProject,
    pub disk_changed: bool,
}

pub(super) struct Report {
    pub diagnostics: Vec<Diagnostic>,
    pub configuration: Option<ManifestIssue>,
}

/// Manifest spans use UTF-8 bytes in BOM-stripped text. Keep optional disk
/// reads on the loader thread, only for errors with a known source field.
pub(super) struct ManifestIssue {
    pub message: String,
    pub range: Option<Range>,
}

impl ManifestIssue {
    fn new(
        message: String,
        manifest: Option<&std::path::Path>,
        span: Option<std::ops::Range<usize>>,
        encoding: PositionEncoding,
    ) -> Self {
        let range = span.and_then(|span| {
            let path = manifest?;
            let text = std::fs::read_to_string(path)
                .inspect_err(|error| tracing::debug!(?path, %error, "cannot locate manifest error"))
                .ok()?;
            manifest_range(&text, span, encoding)
        });
        Self { message, range }
    }
}

fn manifest_range(
    text: &str,
    span: std::ops::Range<usize>,
    encoding: PositionEncoding,
) -> Option<Range> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    folio_ide::range(
        text,
        TextRange {
            start: span.start,
            end: span.end,
        },
        encoding,
    )
}

pub(super) enum Event {
    Watches(u64, WatchPlan, Option<PapyrusDialect>),
    Progress(u64, &'static str, String, Option<(usize, usize)>),
    Ready(u64, Box<Prepared>),
    Finished(u64, Result<Option<Report>, ManifestIssue>),
}

pub(super) struct Loader {
    jobs: Sender<Job>,
    pub events: Receiver<Event>,
}

impl Loader {
    pub fn new(
        cwd: PathBuf,
        manifest: Option<PathBuf>,
        encoding: PositionEncoding,
        home: FolioHome,
        generation: Arc<AtomicU64>,
        shared: folio_project_resolve::io::SharedDeclarations,
    ) -> Self {
        let (jobs, incoming) = mpsc::channel::<Job>();
        let (events, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("folio-project".into())
            .spawn(move || {
                let mut worker = Worker {
                    cwd,
                    manifest,
                    encoding,
                    home,
                    generation,
                    events,
                    cache: LoadCache::for_editor(shared),
                    disk_epoch: 0,
                    checks: checks::ProjectChecks::default(),
                    disk: None,
                    project: ProjectAnalysis::new(),
                };
                while let Ok(job) = incoming.recv() {
                    let revision = job.generation;
                    let result = worker.prepare(job);
                    if worker
                        .events
                        .send(Event::Finished(revision, result))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("start project worker");
        Self {
            jobs,
            events: results,
        }
    }

    pub fn submit(&self, job: Job) -> Result<(), LspError> {
        self.jobs
            .send(job)
            .map_err(|_poisoned| LspError::Protocol("project worker stopped".into()))
    }
}

struct Worker {
    cwd: PathBuf,
    manifest: Option<PathBuf>,
    encoding: PositionEncoding,
    home: FolioHome,
    generation: Arc<AtomicU64>,
    events: Sender<Event>,
    cache: LoadCache,
    disk: Option<ResolvedProject>,
    disk_epoch: u64,
    checks: checks::ProjectChecks,
    project: ProjectAnalysis,
}

impl Worker {
    fn load_failure(&self, error: &LoadError) -> ManifestIssue {
        let span = match error {
            LoadError::Manifest(cause) => cause.span.clone(),
            LoadError::Resolve(cause) => cause
                .location
                .as_ref()
                .filter(|span| span.source == MANIFEST_FILE)
                .map(|span| span.start..span.end),
            _ => None,
        };
        ManifestIssue::new(
            error.to_string(),
            self.manifest.as_deref(),
            span,
            self.encoding,
        )
    }

    /// Refresh disk inputs atomically with respect to the current generation.
    fn refresh_disk(&mut self, job: &Job) -> Result<(), LoadError> {
        if self.disk_epoch == job.disk_epoch
            && let Some(disk) = self.disk.take()
        {
            if job.paths.is_empty() {
                self.disk = Some(disk);
                return Ok(());
            }
            if let Some(updated) =
                disk.refresh_sources(&job.paths, self.project.selected_project())?
            {
                self.disk = Some(updated);
                return Ok(());
            }
        }
        // A failed or cancelled refresh must never make later buffer edits use old disk inputs.
        self.disk = None;
        let events = &self.events;
        let loaded = folio_project_resolve::io::load_editor_with_home(
            &self.cwd,
            self.manifest.as_deref(),
            &self.home,
            &mut self.cache,
            &job.overlays,
            self.project.selected_project(),
            &mut |progress| {
                let event = match progress {
                    LoadProgress::Watches { plan, dialect } => {
                        Event::Watches(job.disk_epoch, plan.clone(), dialect)
                    },
                    LoadProgress::Dependency {
                        completed,
                        total,
                        name,
                    } => Event::Progress(
                        job.generation,
                        "dependencies",
                        if name.is_empty() {
                            "Dependencies loaded".into()
                        } else {
                            format!("Loading dependencies: {name}")
                        },
                        Some((completed, total)),
                    ),
                };
                report_progress(events, event)
            },
        );
        self.disk = Some(loaded?);
        self.disk_epoch = job.disk_epoch;
        Ok(())
    }

    fn prepare(&mut self, job: Job) -> Result<Option<Report>, ManifestIssue> {
        let started = Instant::now();
        let current = Arc::clone(&self.generation);
        let obsolete = || current.load(Ordering::SeqCst) != job.generation;
        // Edits can supersede the analysis without invalidating an SDK decode in progress.
        self.refresh_disk(&job)
            .map_err(|error| self.load_failure(&error))?;
        if obsolete() {
            return Ok(None);
        }
        let load_us = started.elapsed().as_micros();
        let projection_started = Instant::now();
        let disk = self.disk.as_ref().expect("loaded project");
        let disk_changed = job
            .previous
            .as_ref()
            .is_none_or(|prior| !prior.resolved.shares_disk_with(disk));
        let resolved = match self.project.selected_project() {
            Some(previous) => disk.rebase_overlays(job.overlays, previous),
            None => disk.with_overlays(job.overlays),
        }
        .map_err(|error| self.load_failure(&error))?;
        if obsolete() {
            return Ok(None);
        }
        let files = resolved.loaded().source_inputs.len();
        if !report_progress(
            &self.events,
            Event::Progress(
                job.generation,
                "analysis",
                "Analyzing project sources".into(),
                None,
            ),
        ) {
            return Ok(None);
        }
        let snapshot = self
            .project
            .sync_project(&resolved)
            .map_err(|error| ManifestIssue {
                message: error.to_string(),
                range: None,
            })?;
        let projection_us = projection_started.elapsed().as_micros();
        let analysis_started = Instant::now();
        if snapshot
            .view()
            .analysis
            .try_warm_semantics(obsolete)
            .is_err()
            || obsolete()
        {
            return Ok(None);
        }
        self.checks
            .bind(&snapshot.project().loaded().root.manifest.lint_rules);
        let project = EditorProject::new(&snapshot, job.previous.as_ref());
        if obsolete() {
            return Ok(None);
        }
        if !report_progress(
            &self.events,
            Event::Ready(
                job.generation,
                Box::new(Prepared {
                    project,
                    disk_changed,
                }),
            ),
        ) || obsolete()
        {
            return Ok(None);
        }
        let analysis_us = analysis_started.elapsed().as_micros();
        if disk_changed {
            job.outlines.confirm(&self.home, disk);
        }
        let diagnostics_started = Instant::now();
        let diagnostics = self.checks.collect(
            &snapshot,
            self.manifest.as_deref(),
            self.encoding,
            &obsolete,
        );
        tracing::debug!(
            generation = job.generation,
            files,
            load_us,
            projection_us,
            analysis_us,
            diagnostics_us = diagnostics_started.elapsed().as_micros(),
            elapsed_us = started.elapsed().as_micros(),
            "prepared LSP project snapshot"
        );
        Ok(diagnostics)
    }
}

/// Edits keep the receiver alive, but retirement cancels even the disk load
/// at the next dependency boundary.
fn report_progress(sender: &Sender<Event>, event: Event) -> bool {
    if let Err(error) = sender.send(event) {
        tracing::debug!(%error, "discarded project progress after session closed");
        return false;
    }
    true
}

#[cfg(test)]
mod tests;
