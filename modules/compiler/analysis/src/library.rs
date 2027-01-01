//! Source modules use ordinary Reed binding and expansion. They are immutable
//! analysis inputs, never root script providers or deployable artifacts.
use std::sync::OnceLock;

use super::{AnalysisView, Arc, BTreeMap, FileId, Revision, SourceLanguage, Syntax, ViewFile};

#[cfg(test)]
mod tests;

pub struct ReedModule {
    pub name: &'static str,
    pub source: &'static str,
    pub path: &'static str,
    skse: bool,
    file: OnceLock<Arc<ViewFile>>,
}

impl ReedModule {
    const fn new(name: &'static str, path: &'static str, source: &'static str, skse: bool) -> Self {
        Self {
            name,
            path,
            source,
            skse,
            file: OnceLock::new(),
        }
    }

    fn file(&'static self) -> Arc<ViewFile> {
        Arc::clone(self.file.get_or_init(|| {
            let syntax = Syntax::new(self.source, SourceLanguage::Reed);
            Arc::new(ViewFile {
                library: Some(self),
                revision: Revision(0),
                language: SourceLanguage::Reed,
                text: Arc::from(self.source),
                located: syntax.located(),
                syntax,
                lines: OnceLock::new(),
                declarations: OnceLock::new(),
            })
        }))
    }
}

macro_rules! module {
    ($name:literal,skse = $skse:literal) => {
        ReedModule::new(
            $name,
            concat!("reed:/", $name, ".reed"),
            include_str!(concat!("library/", $name, ".reed")),
            $skse,
        )
    };
}

static MODULES: [ReedModule; 14] = [
    module!("CK", skse = false),
    module!("Numbers", skse = false),
    module!("Arrays", skse = false),
    module!("Actors", skse = false),
    module!("ActorValues", skse = false),
    module!("CombatStates", skse = false),
    module!("SitStates", skse = false),
    module!("SleepStates", skse = false),
    module!("Menus", skse = true),
    module!("CameraStates", skse = true),
    module!("Keys", skse = true),
    module!("ControlNames", skse = true),
    module!("Forms", skse = true),
    module!("Strings", skse = true),
];

/// The build fingerprint includes the exact texts available to this project.
pub fn reed_modules(skse: bool) -> impl Iterator<Item = &'static ReedModule> {
    MODULES.iter().filter(move |module| skse || !module.skse)
}

pub(super) fn requires_skse(name: &str) -> bool {
    MODULES
        .iter()
        .any(|module| module.skse && module.name == name)
}

pub(super) fn include(files: &mut BTreeMap<FileId, Arc<ViewFile>>, skse: bool) {
    if !files
        .values()
        .any(|file| file.language == SourceLanguage::Reed)
    {
        return;
    }
    // Host file IDs are caller-supplied. Use free slots from the opposite end
    // of the range to keep project file identities stable across edits.
    let mut ids = (0..u32::MAX).rev().map(FileId);
    for module in reed_modules(skse) {
        let id = ids
            .find(|id| !files.contains_key(id))
            .expect("free analysis file ID");
        files.insert(id, module.file());
    }
}

impl AnalysisView {
    /// A virtual source retains its original file identity through inline expansion.
    pub fn reed_module(&self, file: FileId) -> Option<&'static ReedModule> {
        self.files.get(&file)?.library
    }

    /// Open only the embedded module selected by this view. A project can
    /// provide its own module or script of the same name.
    pub fn reed_module_file(&self, name: &str) -> Option<FileId> {
        let (&file, _) = self
            .files
            .iter()
            .rev()
            .find(|(_, input)| input.library.is_some_and(|module| module.name == name))?;
        self.hir(file).map(|_| file)
    }
}
