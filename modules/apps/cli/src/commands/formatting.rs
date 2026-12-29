//! Conditional publication of one already-checked formatting candidate.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use folio_project_resolve::io::is_link;

use super::CliError;

const BOM: &[u8] = "\u{feff}".as_bytes();

pub(super) struct Change {
    path: PathBuf,
    original: Arc<str>,
    candidate: String,
    bom: bool,
}

impl Change {
    pub(super) fn new(path: PathBuf, original: Arc<str>, candidate: String, bom: bool) -> Self {
        Self {
            path,
            original,
            candidate,
            bom,
        }
    }

    pub(super) fn path(&self) -> &Path { &self.path }

    fn matches(&self, bytes: &[u8]) -> bool {
        let text = if self.bom {
            bytes.strip_prefix(BOM)
        } else {
            Some(bytes)
        };
        text == Some(self.original.as_bytes())
    }

    fn write_candidate(&self, out: &mut impl Write) -> io::Result<()> {
        if self.bom {
            out.write_all(BOM)?;
        }
        out.write_all(self.candidate.as_bytes())
    }

    fn check(&self, path: &Path) -> io::Result<File> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || is_link(&metadata) || metadata.permissions().readonly() {
            return Err(io::Error::other("expected a writable regular source file"));
        }
        let mut options = OpenOptions::new();
        options.read(true);
        // Keep the displaced revision closed to writers until installation completes.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0x1 | 0x4); // FILE_SHARE_READ | FILE_SHARE_DELETE
        }
        let mut file = options.open(path)?;
        #[cfg(unix)]
        file.try_lock()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if !self.matches(&bytes) {
            return Err(io::Error::other("source changed during formatting"));
        }
        Ok(file)
    }

    pub(super) fn preflight(&self) -> Result<(), CliError> {
        self.check(&self.path)
            .map(drop)
            .map_err(|cause| self.error(&cause))
    }

    fn error(&self, cause: &io::Error) -> CliError {
        CliError::Format(format!("cannot format {}: {cause}", self.path.display()))
    }

    pub(super) fn install(&self) -> Result<(), CliError> {
        self.replace().map_err(|cause| self.error(&cause))
    }

    fn replace(&self) -> io::Result<()> {
        let staging = Staging::reserve(&self.path)?;
        let mut file = File::create_new(&staging.candidate)?;
        self.write_candidate(&mut file)?;
        file.sync_all()?;
        drop(file);

        // Establish no-clobber support before moving any input off its public path.
        let probe = staging.directory.join("probe");
        fs::hard_link(&staging.candidate, &probe)?;
        fs::remove_file(probe)?;

        let backup = staging.directory.join("original");
        fs::rename(&self.path, &backup)?;
        let result = self.check(&backup).and_then(|original| {
            fs::set_permissions(&staging.candidate, original.metadata()?.permissions())?;
            fs::hard_link(&staging.candidate, &self.path)?;
            Ok(original)
        });
        if let Err(cause) = &result {
            // A save may have recreated the destination. Always leave that save intact.
            if let Err(restore) = fs::hard_link(&backup, &self.path) {
                return Err(io::Error::other(format!(
                    "{cause}; cannot restore original ({restore}), preserved at {}",
                    backup.display()
                )));
            }
        }
        if let Err(cause) = fs::remove_file(&backup) {
            tracing::warn!(path = %backup.display(), %cause, "retained original source");
        }
        result.map(drop)
    }
}

struct Staging {
    directory: PathBuf,
    candidate: PathBuf,
}

impl Staging {
    fn reserve(path: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let directory = path.with_file_name(format!(".folio-fmt-{}-{id}", std::process::id()));
            match fs::create_dir(&directory) {
                Ok(()) => {
                    return Ok(Self {
                        candidate: directory.join("formatted"),
                        directory,
                    });
                },
                Err(cause) if cause.kind() == io::ErrorKind::AlreadyExists => {},
                Err(cause) => return Err(cause),
            }
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // Never recursively clean a directory that may contain a recovery copy.
        for result in [
            fs::remove_file(&self.candidate),
            fs::remove_dir(&self.directory),
        ] {
            if let Err(cause) = result
                && cause.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(path = %self.directory.display(), %cause, "retained formatting files");
            }
        }
    }
}

#[cfg(test)]
mod tests;
