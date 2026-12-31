//! Syntax-only requests share the query pool but do not wait for project analysis.
use std::sync::{OnceLock, atomic::AtomicBool};

use folio_ide::{DocumentSymbol, IdeSnapshot, Outline, PositionIndex, Range};
use folio_profiles::SourceLanguage;
use folio_project_resolve::io::{RootSources, load_symbol_sources};

use super::{
    Arc, BTreeMap, BTreeSet, FileId, FolioHome, Mutex, Ordering, Output, Path, PathBuf,
    PositionEncoding, Server, Value,
    documents::{OpenUris, SessionDocuments},
    json, requests, scheduling, send,
};
use crate::protocol::range_json;

type Catalog = Arc<Mutex<Option<Arc<RootSources>>>>;
type Slot = Arc<Mutex<Option<Entry>>>;

#[derive(Clone, Default)]
pub(super) struct Cache(Arc<Mutex<BTreeMap<PathBuf, Slot>>>);

impl Cache {
    /// Finish caching an early document outline only after verifying it against disk.
    pub fn confirm(&self, home: &FolioHome, project: &folio_project_resolve::ResolvedProject) {
        let slots = self.0.lock().expect("symbol slots");
        let candidates = project
            .disk_sources()
            .iter()
            .filter_map(|source| Some((Arc::clone(slots.get(&source.canonical_path)?), source)))
            .collect::<Vec<_>>();
        drop(slots);
        for (slot, source) in candidates {
            if let Some(entry) = slot.lock().expect("file outline").as_mut()
                && entry.text == source.text
                && entry.language
                    == SourceLanguage::for_path(&source.canonical_path, project.context().dialect())
            {
                entry.persist(home);
            }
        }
    }
}

type Pending = Arc<Mutex<BTreeMap<String, (Option<PathBuf>, Arc<AtomicBool>)>>>;

/// A catalog is populated on first search only. Loading it never resolves an SDK.
#[derive(Default)]
pub(super) struct Index {
    catalogs: BTreeMap<PathBuf, Catalog>,
    pub cache: Cache,
    pending: Pending,
}

pub(super) struct Transport {
    pub pool: Arc<scheduling::QueryPool>,
    pub output: Output,
    pub home: FolioHome,
    pub encoding: PositionEncoding,
}

/// Search all roots against one revision, including shared files in cold catalogs.
pub(super) struct SearchDocuments {
    opened: OpenUris,
    buffers: BTreeMap<PathBuf, Arc<str>>,
}

impl SearchDocuments {
    pub fn capture(live: &SessionDocuments) -> Self {
        Self {
            opened: live.opened.clone(),
            buffers: live
                .files
                .overlays()
                .map(|(path, text)| (path.clone(), Arc::clone(text)))
                .collect(),
        }
    }
}

struct Entry {
    text: Arc<str>,
    language: SourceLanguage,
    outline: Arc<Outline>,
    ranges: OnceLock<BTreeMap<usize, Range>>,
    persisted: bool,
}

impl Entry {
    fn persist(&mut self, home: &FolioHome) {
        if !self.persisted
            && let Ok(bytes) = serde_json::to_vec(&self.outline.symbols)
        {
            home.write_editor_cache(&key(&self.text, self.language), &bytes);
            self.persisted = true;
        }
    }
}

struct Source {
    path: PathBuf,
    text: Arc<str>,
    language: SourceLanguage,
    disk: bool,
    ready: Option<(IdeSnapshot, FileId)>,
}

impl Source {
    fn ready(
        project: &Server,
        path: &Path,
        text: &str,
        language: SourceLanguage,
    ) -> Option<(IdeSnapshot, FileId)> {
        let project = project.project.as_ref()?;
        let file = *project.documents.paths.get(path)?;
        let analysis = project.view.analysis();
        (analysis.language(file)? == language && analysis.text(file)? == text)
            .then(|| (project.view.clone(), file))
    }

    fn positions(&self) -> PositionIndex<'_> {
        self.ready
            .as_ref()
            .and_then(|(view, file)| view.positions(*file))
            .unwrap_or_else(|| PositionIndex::new(&self.text))
    }

    fn load(&self, home: &FolioHome, read_cache: bool) -> Entry {
        let cached = read_cache
            .then(|| home.read_editor_cache(&key(&self.text, self.language)))
            .flatten()
            .and_then(|bytes| decode(&bytes, &self.text));
        let persisted = cached.is_some();
        let outline = cached
            .map(|symbols| Arc::new(Outline::new(symbols)))
            .or_else(|| {
                self.ready
                    .as_ref()
                    .and_then(|(view, file)| view.outline(*file))
            })
            .unwrap_or_else(|| {
                Arc::new(Outline::new(folio_ide::syntax_outline(
                    &self.text,
                    self.language,
                )))
            });
        tracing::debug!(?self.path,persisted,"prepared editor outline");
        Entry {
            text: Arc::clone(&self.text),
            language: self.language,
            outline,
            ranges: OnceLock::new(),
            persisted,
        }
    }

    fn cached<T>(&self, cache: &Cache, home: &FolioHome, action: impl FnOnce(&Entry) -> T) -> T {
        let slot = Arc::clone(
            cache
                .0
                .lock()
                .expect("symbol slots")
                .entry(self.path.clone())
                .or_default(),
        );
        let mut slot = slot.lock().expect("file outline");
        if slot.as_ref().is_none_or(|entry| {
            entry.language != self.language
                || (!Arc::ptr_eq(&entry.text, &self.text) && entry.text != self.text)
        }) {
            // Probe disk on first access or for known disk text, never on every edit.
            *slot = Some(self.load(home, slot.is_none() || self.disk));
        }
        let entry = slot.as_mut().expect("loaded outline");
        if let Some((view, file)) = &self.ready {
            view.seed_outline(*file, Arc::clone(&entry.outline));
        }
        if self.disk {
            entry.persist(home);
        }
        action(entry)
    }
}

fn key(text: &str, language: SourceLanguage) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"folio-outline-v2");
    hash.update(env!("CARGO_PKG_VERSION").as_bytes());
    hash.update(match language {
        SourceLanguage::Papyrus(dialect) => dialect.as_str().as_bytes(),
        SourceLanguage::Reed => b"reed",
    });
    hash.update(text.as_bytes());
    hash.finalize().to_hex().to_string()
}

/// `serde_json`'s depth bound and the declaration/name ranges protect subsequent UTF-16 conversion.
fn decode(bytes: &[u8], text: &str) -> Option<Vec<DocumentSymbol>> {
    fn valid(items: &[DocumentSymbol], text: &str) -> bool {
        items.iter().all(|item| {
            let name = item.selection_range;
            item.range.start <= name.start
                && name.end <= item.range.end
                && text.get(item.range.start..item.range.end).is_some()
                && text.get(name.start..name.end) == Some(item.name.as_str())
                && valid(&item.children, text)
        })
    }
    let symbols: Vec<DocumentSymbol> = serde_json::from_slice(bytes).ok()?;
    valid(&symbols, text).then_some(symbols)
}

impl Index {
    pub fn discover(&mut self, manifests: impl Iterator<Item = PathBuf>) {
        let paths = manifests.collect::<BTreeSet<_>>();
        self.catalogs.retain(|path, _| paths.contains(path));
        for path in paths {
            self.catalogs.entry(path).or_default();
        }
    }

    pub fn manifest_changed(&mut self, manifest: &Path) {
        self.cancel_all();
        if manifest.is_file() {
            self.catalogs.entry(manifest.to_owned()).or_default();
        } else {
            self.catalogs.remove(manifest);
        }
        self.release(manifest);
    }

    /// Keep a discovered manifest searchable without pinning its previous source text.
    pub fn release(&mut self, manifest: &Path) {
        if let Some(catalog) = self.catalogs.get_mut(manifest) {
            *catalog = Catalog::default();
        }
        if let Some(parent) = manifest.parent() {
            self.cache
                .0
                .lock()
                .expect("symbol slots")
                .retain(|path, _| !path.starts_with(parent));
        }
    }

    fn invalidate_catalogs(&mut self, path: &Path) {
        for (manifest, slot) in &mut self.catalogs {
            // A shared module can live outside every workspace folder. Retire
            // an in-flight scan as well, without blocking the event loop.
            let affected = manifest.parent().is_some_and(|base| path.starts_with(base))
                || slot.try_lock().map_or(true, |catalog| {
                    catalog.as_ref().is_some_and(|root| {
                        root.module_roots.iter().any(|dir| path.starts_with(dir))
                    })
                });
            if affected {
                *slot = Catalog::default();
            }
        }
    }

    pub fn invalidate(&mut self, path: &Path) {
        self.invalidate_catalogs(path);
        self.edit(path);
        if !path.exists() {
            self.cache.0.lock().expect("symbol slots").remove(path);
        }
    }

    pub fn edit(&self, path: &Path) {
        for (file, flag) in self.pending.lock().expect("symbol requests").values() {
            if file.as_deref().is_none_or(|p| p == path) {
                flag.store(true, Ordering::Release);
            }
        }
    }

    pub fn cancel(&self, id: &Value) {
        if let Some((_, flag)) = self
            .pending
            .lock()
            .expect("symbol requests")
            .get(&id.to_string())
        {
            flag.store(true, Ordering::Release);
        }
    }

    pub fn cancel_all(&self) {
        for (_, flag) in self.pending.lock().expect("symbol requests").values() {
            flag.store(true, Ordering::Release);
        }
    }

    fn submit(
        &self,
        id: &Value,
        file: Option<PathBuf>,
        pool: &scheduling::QueryPool,
        output: &Output,
        run: impl FnOnce(&AtomicBool) -> Value + Send + 'static,
    ) {
        let flag = Arc::new(AtomicBool::new(false));
        let key = id.to_string();
        let meta = scheduling::QueryMeta {
            id: key.clone(),
            project: String::new(),
            generation: 0,
            interactive: true,
            coalesce_key: None,
        };
        self.pending
            .lock()
            .expect("symbol requests")
            .insert(key.clone(), (file, Arc::clone(&flag)));
        let finish = |cancelled: bool| {
            let pending = Arc::clone(&self.pending);
            let output = Arc::clone(output);
            let id = id.clone();
            let key = key.clone();
            move |value: Value| {
                let mut guard = pending.lock().expect("symbol requests");
                let Some((_, flag)) = guard.remove(&key) else {
                    return;
                };
                let response = if cancelled || flag.load(Ordering::Acquire) {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"symbol request cancelled"}})
                } else {
                    let mut result = json!({"jsonrpc":"2.0","id":id});
                    result["result"] = value;
                    result
                };
                if let Err(error) = send(&output, &response) {
                    tracing::error!(?error, "sending symbol response");
                }
            }
        };
        let complete = finish(false);
        let cancel = finish(true);
        if !pool.submit(
            meta,
            move || {
                let value = if flag.load(Ordering::Acquire) {
                    Value::Null
                } else {
                    run(&flag)
                };
                complete(value);
            },
            move || cancel(Value::Null),
        ) {
            finish(true)(Value::Null);
        }
    }

    pub fn document(
        &self,
        id: &Value,
        path: &Path,
        text: Arc<str>,
        language: SourceLanguage,
        server: &Server,
        transport: Transport,
    ) {
        let ready = Source::ready(server, path, &text, language);
        let disk = server
            .project
            .as_ref()
            .is_some_and(|p| p.resolved.disk_source(path).is_some_and(|s| s.text == text));
        let source = Source {
            path: path.to_owned(),
            text,
            language,
            disk,
            ready,
        };
        let cache = self.cache.clone();
        self.submit(
            id,
            Some(path.to_owned()),
            &transport.pool,
            &transport.output,
            move |_| {
                source.cached(&cache, &transport.home, |entry| {
                    let positions = source.positions();
                    Value::Array(
                        entry
                            .outline
                            .symbols
                            .iter()
                            .filter_map(|item| {
                                requests::document_symbol_json(&positions, item, transport.encoding)
                            })
                            .collect(),
                    )
                })
            },
        );
    }

    fn snapshots(
        &mut self,
        servers: &BTreeMap<String, Server>,
        is_source: impl Fn(&Path, &Path) -> bool,
    ) -> Vec<ProjectSources> {
        let mut catalogs = self.catalogs.clone();
        let mut snapshots = Vec::new();
        for server in servers.values() {
            let Some(path) = server.manifest_path.as_ref() else {
                continue;
            };
            let ready = server.project.as_ref().filter(|_| !server.loading);
            let fallback = if ready.is_none() {
                Some(Arc::clone(self.catalogs.entry(path.clone()).or_default()))
            } else {
                None
            };
            catalogs.remove(path);
            let open_roots = server
                .documents
                .opened
                .paths()
                .filter(|file| ready.is_none() && is_source(path, file))
                .cloned()
                .collect();
            snapshots.push(ProjectSources {
                manifest: path.clone(),
                ready: ready.cloned(),
                fallback,
                open_roots,
            });
        }
        snapshots.extend(catalogs.into_iter().map(|(manifest, slot)| ProjectSources {
            manifest,
            fallback: Some(slot),
            ..Default::default()
        }));
        snapshots
    }

    pub fn search(
        &mut self,
        id: &Value,
        query: &str,
        servers: &BTreeMap<String, Server>,
        is_source: impl Fn(&Path, &Path) -> bool,
        documents: SearchDocuments,
        transport: Transport,
    ) {
        let snapshots = self.snapshots(servers, is_source);
        let query = query.to_ascii_lowercase();
        let cache = self.cache.clone();
        self.submit(
            id,
            None,
            &transport.pool,
            &transport.output,
            move |cancelled| {
                let mut results = Vec::new();
                for mut project in snapshots {
                    if cancelled.load(Ordering::Acquire) {
                        return Value::Null;
                    }
                    let Some((name, sources)) = project.sources(&documents.buffers) else {
                        continue;
                    };
                    for source in sources {
                        if cancelled.load(Ordering::Acquire) {
                            return Value::Null;
                        }
                        source.cached(&cache, &transport.home, |entry| {
                            let mut matches = entry.outline.search(&query).peekable();
                            if matches.peek().is_none() {
                                return;
                            }
                            let Some(uri) = documents.opened.uri(&source.path) else {
                                return;
                            };
                            for item in matches {
                                if cancelled.load(Ordering::Acquire) {
                                    break;
                                }
                                let ranges = entry.ranges.get_or_init(|| {
                                    let positions = source.positions();
                                    entry
                                        .outline
                                        .search("")
                                        .filter_map(|symbol| {
                                            Some((
                                                symbol.range.start,
                                                positions
                                                    .range(symbol.range, transport.encoding)?,
                                            ))
                                        })
                                        .collect()
                                });
                                if let Some(range) = ranges.get(&item.range.start) {
                                    results.push(search_result(&name, &uri, &item, *range));
                                }
                            }
                        });
                    }
                }
                Value::Array(results)
            },
        );
    }
}

fn search_result(
    name: &str,
    uri: &str,
    item: &folio_ide::WorkspaceSymbol<'_>,
    range: Range,
) -> Value {
    let container = item
        .container
        .map_or_else(|| name.to_owned(), |s| format!("{name} · {s}"));
    json!({"name":item.name,"kind":item.kind,"containerName":container,
        "location":{"uri":uri,"range":range_json(range)}})
}

#[derive(Default)]
struct ProjectSources {
    manifest: PathBuf,
    ready: Option<super::project::EditorProject>,
    fallback: Option<Catalog>,
    open_roots: BTreeSet<PathBuf>,
}

impl ProjectSources {
    fn sources(&mut self, buffers: &BTreeMap<PathBuf, Arc<str>>) -> Option<(String, Vec<Source>)> {
        if let Some(project) = &self.ready {
            let name = project.resolved.loaded().root.manifest.name.clone();
            let analysis = project.view.analysis();
            let sources = project
                .documents
                .files
                .iter()
                .map(|(&file, path)| {
                    Some(Source {
                        path: path.clone(),
                        text: analysis.shared_text(file)?,
                        language: analysis.language(file)?,
                        disk: !buffers.contains_key(path),
                        ready: Some((project.view.clone(), file)),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            return Some((name, sources));
        }
        let root = self.catalog()?;
        let name = root.package_name.clone();
        let mut open_roots = std::mem::take(&mut self.open_roots);
        let mut sources = root
            .inputs
            .iter()
            .map(|src| {
                open_roots.remove(&src.canonical_path);
                let text = Arc::clone(buffers.get(&src.canonical_path).unwrap_or(&src.text));
                Source {
                    path: src.canonical_path.clone(),
                    disk: Arc::ptr_eq(&text, &src.text) || text == src.text,
                    text,
                    language: SourceLanguage::for_path(&src.canonical_path, root.dialect),
                    ready: None,
                }
            })
            .collect::<Vec<_>>();
        // Include new, unsaved root sources even while the project is still analyzing.
        sources.extend(open_roots.into_iter().filter_map(|path| {
            Some(Source {
                language: SourceLanguage::for_path(&path, root.dialect),
                text: Arc::clone(buffers.get(&path)?),
                path,
                disk: false,
                ready: None,
            })
        }));
        Some((name, sources))
    }

    fn catalog(&self) -> Option<Arc<RootSources>> {
        // Concurrent searches of one cold Mod share the scan. A failed load is retriable.
        let mut slot = self.fallback.as_ref()?.lock().expect("root source catalog");
        if let Some(root) = slot.as_ref() {
            return Some(Arc::clone(root));
        }
        let root = load_symbol_sources(Path::new("."), Some(&self.manifest))
            .map_err(|error| tracing::warn!(?error,manifest=%self.manifest.display(),"could not index project sources"))
            .ok()?;
        Some(Arc::clone(slot.insert(Arc::new(root))))
    }
}

#[cfg(test)]
mod tests;
