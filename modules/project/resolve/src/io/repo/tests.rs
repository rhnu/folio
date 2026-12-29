use super::*;

#[test]
fn missing_carriers_and_directories_share_the_resolved_ancestor() {
    let home = Path::new("home");
    let actual = Path::new("resolved-home");
    for path in repo_candidates(&home.join("repo"), "ck/api") {
        let resolved = resolve_existing_ancestor(&path, |candidate| {
            if candidate == home {
                Ok(actual.into())
            } else {
                Err(std::io::ErrorKind::NotFound.into())
            }
        })
        .unwrap();
        assert_eq!(
            resolved,
            actual.join("repo/ck").join(path.file_name().unwrap())
        );
    }
}

#[test]
#[cfg(windows)]
fn windows_candidate_keeps_the_canonical_prefix_when_its_parents_appear() {
    let declared = Path::new(r"C:\home\repo\missing\api.json");
    let before = resolve_existing_ancestor(declared, |path| {
        if path == Path::new(r"C:\home") {
            Ok(r"\\?\C:\home".into())
        } else {
            Err(std::io::ErrorKind::NotFound.into())
        }
    })
    .unwrap();
    assert_eq!(before, Path::new(r"\\?\C:\home\repo\missing\api.json"));
}

#[test]
fn missing_path_recovery_keeps_access_errors() {
    let input = Path::new("home/repo/ck/api.json");
    let error =
        resolve_existing_ancestor(input, |_| Err(std::io::ErrorKind::PermissionDenied.into()))
            .unwrap_err();
    assert!(matches!(error, LoadError::Io { path, cause, .. }
        if path == input && cause.kind() == std::io::ErrorKind::PermissionDenied));
}

#[test]
fn version_periods_are_not_format_suffixes() {
    assert_eq!(
        repo_candidates(Path::new("/repo"), "ck/1.6.1170.0"),
        vec![
            PathBuf::from("/repo/ck/1.6.1170.0.fdecl"),
            PathBuf::from("/repo/ck/1.6.1170.0.json")
        ]
    );
    assert_eq!(
        repo_candidates(Path::new("/repo"), "ck/1.6.1170.0.json"),
        vec![PathBuf::from("/repo/ck/1.6.1170.0.json")]
    );
}

#[test]
fn ambiguity_requires_explicit_format() {
    let candidates = repo_candidates(Path::new("/repo"), "api");
    assert!(matches!(
        select_candidate(Path::new("/repo"), "api", &candidates, &candidates),
        Err(LoadError::RepoAmbiguous { .. })
    ));
    assert_eq!(
        select_candidate(Path::new("/repo"), "api", &candidates, &candidates[..1]).unwrap(),
        candidates[0]
    );
}

#[test]
fn explicit_home_must_be_absolute() {
    assert!(FolioHome::from_values(Some(std::ffi::OsStr::new("relative")), None).is_err());
}

#[test]
fn format_suffix_is_case_insensitive_without_changing_the_key() {
    assert_eq!(
        repo_candidates(Path::new("/repo"), "api.JSON"),
        vec![PathBuf::from("/repo/api.JSON")]
    );
    assert_eq!(
        explicit_format("api.FDECL"),
        Some(DeclarationFormat::Binary)
    );
}
