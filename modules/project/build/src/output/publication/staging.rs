//! Adjacent staging keeps hard links and rollback copies on the destination volume.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use tracing::warn;

use super::{Change, OutputError, error, existing_plain_artifact, read_verified};

/// A batch can span two volumes when the configured output directory changes.
#[derive(Default)]
pub(super) struct Staging {
    directories: BTreeMap<PathBuf, PathBuf>,
    temporary: Vec<PathBuf>,
}

impl Staging {
    fn reserve(&mut self, parent: &Path) -> Result<PathBuf, OutputError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if let Some(directory) = self.directories.get(parent) {
            return Ok(directory.clone());
        }
        let directory = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".folio-stage-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(cause) if cause.kind() == io::ErrorKind::AlreadyExists => {},
                Err(cause) => return Err(error("reserve output staging", &path, cause)),
            }
        };
        self.directories
            .insert(parent.to_owned(), directory.clone());

        // Establish no-clobber support before moving any visible file, even in
        // a directory where all we plan to do is remove stale outputs.
        let probe = directory.join("probe");
        let link = directory.join("link");
        File::create_new(&probe).map_err(|cause| error("create link probe", &probe, cause))?;
        self.temporary.push(probe.clone());
        fs::hard_link(&probe, &link)
            .map_err(|cause| error("check output hard-link support", parent, cause))?;
        self.temporary.push(link);
        Ok(directory)
    }

    pub(super) fn prepare<'a>(
        &mut self,
        index: usize,
        change: Change<'a>,
    ) -> Result<Pending<'a>, OutputError> {
        let parent = change.destination.parent().ok_or_else(|| {
            error(
                "stage output",
                &change.destination,
                "missing parent directory",
            )
        })?;
        let slot = self.reserve(parent)?.join(index.to_string());
        if let Some(source) = &change.source {
            let bytes = read_verified(&source.path, source.digest)?
                .ok_or_else(|| error("stage output", &source.path, "artifact digest mismatch"))?;
            let path = slot.with_extension("new");
            let mut file = File::create_new(&path)
                .map_err(|cause| error("create staged output", &path, cause))?;
            self.temporary.push(path.clone());
            file.write_all(&bytes)
                .map_err(|cause| error("write staged output", &path, cause))?;
            file.sync_all()
                .map_err(|cause| error("sync staged output", &path, cause))?;
        }
        Ok(Pending {
            change,
            slot,
            displaced: false,
            installed: false,
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        for path in &self.temporary {
            remove_temporary(path);
        }
        // Recovery copies are never on the temporary list. A nonempty directory
        // must survive cleanup so the reported recovery paths stay usable.
        for directory in self.directories.values() {
            if let Err(cause) = fs::remove_dir(directory)
                && cause.kind() != io::ErrorKind::NotFound
            {
                warn!(path = %directory.display(), %cause, "retained output staging directory");
            }
        }
    }
}

pub(super) struct Pending<'a> {
    change: Change<'a>,
    slot: PathBuf,
    displaced: bool,
    installed: bool,
}

impl Pending<'_> {
    pub(super) fn install(&mut self) -> Result<(), OutputError> {
        let _original = if let Some(prior) = &self.change.prior {
            if !existing_plain_artifact(&prior.path)? {
                return Err(error("displace output", &prior.path, "file disappeared"));
            }
            let backup = self.slot.with_extension("old");
            move_aside(&prior.path, &backup)?;
            // Rollback must include this file even when validation fails.
            self.displaced = true;
            Some(checked_copy(&backup, prior.digest)?)
        } else {
            None
        };
        if self.change.source.is_some() {
            let destination = &self.change.destination;
            fs::hard_link(self.slot.with_extension("new"), destination)
                .map_err(|cause| error("install output without overwriting", destination, cause))?;
            self.installed = true;
        }
        Ok(())
    }

    pub(super) fn verify_removal(&self) -> Result<(), OutputError> {
        let destination = &self.change.destination;
        if self.change.source.is_none() && existing_plain_artifact(destination)? {
            return Err(error(
                "remove stale output",
                destination,
                "file was recreated",
            ));
        }
        Ok(())
    }

    pub(super) fn commit(&self) {
        if let Some(prior) = &self.change.prior {
            // A writer with a preexisting handle or another hard link may have
            // edited the displaced revision while later files were installed.
            let backup = self.slot.with_extension("old");
            if let Err(cause) = discard_unchanged(&backup, prior.digest) {
                warn!(path = %backup.display(), %cause, "preserved changed output backup");
            }
        }
    }

    pub(super) fn rollback(&self, failure: &mut OutputError) {
        if self.installed
            && let Some(source) = &self.change.source
            && let Err(cause) = self.retract(source.digest)
        {
            write!(failure.cause, ". {cause}").expect("writing a string cannot fail");
        }
        if self.displaced
            && let Some(prior) = &self.change.prior
            && let Err(cause) = restore(&self.slot.with_extension("old"), &prior.path)
        {
            write!(failure.cause, ". {cause}").expect("writing a string cannot fail");
        }
    }

    fn retract(&self, digest: &str) -> Result<(), OutputError> {
        let destination = &self.change.destination;
        // Leave an observed save in place. A replacement can still race the
        // rename, so also check what we actually removed before discarding it.
        let current = checked_copy(destination, digest)?;
        let observed = self.slot.with_extension("saved");
        move_aside(destination, &observed)?;
        drop(current);
        if let Err(mut cause) = discard_unchanged(&observed, digest) {
            if let Err(recovery) = restore(&observed, destination) {
                write!(cause.cause, ". {recovery}").expect("writing a string cannot fail");
            } else {
                write!(
                    cause.cause,
                    ". Preserved current file at {}",
                    destination.display()
                )
                .expect("writing a string cannot fail");
            }
            return Err(cause);
        }
        Ok(())
    }
}

fn move_aside(path: &Path, copy: &Path) -> Result<(), OutputError> {
    if existing_plain_artifact(copy)? {
        return Err(error("displace output", copy, "backup path is occupied"));
    }
    fs::rename(path, copy).map_err(|cause| error("displace output", path, cause))
}

/// Never replace a path that a concurrent save has already recreated.
fn restore(copy: &Path, destination: &Path) -> Result<(), OutputError> {
    if !existing_plain_artifact(copy)? {
        return Err(error("restore output", copy, "recovery copy disappeared"));
    }
    fs::hard_link(copy, destination).map_err(|cause| {
        error(
            "restore output",
            destination,
            format!("{cause}. Recovery copy at {}", copy.display()),
        )
    })?;
    remove_temporary(copy);
    Ok(())
}

/// Keep the checked file closed to Windows writers during the operation. Unix
/// file locks protect against cooperating writers without retaining one handle
/// per artifact throughout publication.
fn checked_copy(path: &Path, digest: &str) -> Result<File, OutputError> {
    if !existing_plain_artifact(path)? {
        return Err(error("verify output revision", path, "file disappeared"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1 | 0x4); // FILE_SHARE_READ | FILE_SHARE_DELETE
    }
    let mut file = options
        .open(path)
        .map_err(|cause| error("open output revision", path, cause))?;
    #[cfg(unix)]
    file.try_lock()
        .map_err(|cause| error("lock output revision", path, cause))?;
    let actual = blake3::Hasher::new()
        .update_reader(&mut file)
        .map_err(|cause| error("read output revision", path, cause))?
        .finalize();
    if actual.to_hex().as_str() != digest {
        return Err(error(
            "verify output revision",
            path,
            "file changed during publication",
        ));
    }
    Ok(file)
}

fn discard_unchanged(path: &Path, digest: &str) -> Result<(), OutputError> {
    let _file = checked_copy(path, digest)?;
    remove_temporary(path);
    Ok(())
}

fn remove_temporary(path: &Path) {
    if let Err(cause) = fs::remove_file(path)
        && cause.kind() != io::ErrorKind::NotFound
    {
        warn!(path = %path.display(), %cause, "retained output staging file");
    }
}
