//! Map archive/loose inputs to new files before writing the first result.
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use folio_pex_tools::input::Input;
use folio_project_resolve::io::is_link;

use super::Failure;

/// Work out all collisions up front. Do not pick a winner based on traversal order.
pub(super) fn plan(
    inputs: &[Input],
    target: Option<&Path>,
    extension: &str,
) -> Vec<Result<Option<PathBuf>, Failure>> {
    let Some(root) = target else {
        return inputs.iter().map(|_| Ok(None)).collect();
    };
    let single_file = !root.is_dir()
        && root
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension));
    if single_file && inputs.len() != 1 {
        return inputs
            .iter()
            .map(|_| {
                Err(Failure::invalid(
                    "select one input or specify an output directory",
                ))
            })
            .collect();
    }
    if !single_file
        && !root.is_dir()
        && root.extension().is_some_and(|ext| {
            ["pex", "fpas", "pas", "psc", "folio", "bsa"]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
    {
        return inputs
            .iter()
            .map(|_| {
                Err(Failure::invalid(format!(
                    "expected a .{extension} output or a directory"
                )))
            })
            .collect();
    }
    let mut paths: Vec<_> = inputs
        .iter()
        .map(|input| {
            if single_file {
                return Ok(Some(root.to_owned()));
            }
            if input.relative.as_os_str().is_empty()
                || input
                    .relative
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(Failure::invalid(format!(
                    "invalid relative output path {}",
                    input.relative.display()
                )));
            }
            Ok(Some(root.join(&input.relative).with_extension(extension)))
        })
        .collect();
    let mut seen = HashMap::new();
    for i in 0..paths.len() {
        let Ok(Some(path)) = &paths[i] else {
            continue;
        };
        if let Some(previous) = seen.insert(path.to_string_lossy().to_lowercase(), i) {
            let reason = format!(
                "{} is requested by several inputs, select a single source or archive entry",
                path.display()
            );
            paths[previous] = Err(Failure::invalid(reason.clone()));
            paths[i] = Err(Failure::invalid(reason));
        }
    }
    paths
}

fn prepare(parent: &Path) -> Result<(), Failure> {
    let absolute = std::path::absolute(parent).map_err(|e| Failure::io(e.to_string()))?;
    for path in absolute.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(path) {
            Ok(meta) if !meta.is_dir() || is_link(&meta) => {
                return Err(Failure::invalid(format!(
                    "{} is not a regular directory",
                    path.display()
                )));
            },
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path)
                .map_err(|e| Failure::io(format!("cannot create {}: {e}", path.display())))?,
            Err(error) => {
                return Err(Failure::io(format!(
                    "cannot inspect {}: {error}",
                    path.display()
                )));
            },
        }
    }
    Ok(())
}

/// Never truncate a source, a previous edit or another producer's output.
pub(super) fn save(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        prepare(parent)?;
    }
    let mut file = File::create_new(path)
        .map_err(|e| Failure::io(format!("cannot create {}: {e}", path.display())))?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.flush()) {
        drop(file);
        let cleanup = fs::remove_file(path).err().map_or_else(String::new, |e| {
            format!(" (failed to remove partial output: {e})")
        });
        return Err(Failure::io(format!(
            "cannot write {}: {error}{cleanup}",
            path.display()
        )));
    }
    Ok(())
}
