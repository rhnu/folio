use super::*;
use crate::tests::support as test_support;

#[test]
fn mixed_project_uses_primary_names_and_never_schedules_impl_or_module_outputs() {
    let project = crate::tests::with_folio_sources(&[
        ("Bundle", "script zFirst {} script Abc {}"),
        ("Behavior", "impl Abc;"),
        ("Utilities", "module Shared;"),
    ]);
    assert_eq!(project.metadata().packages.last().unwrap().language, None);
    let plan = project_plan(&project).unwrap();
    let outputs = plan.units[0]
        .scripts
        .iter()
        .map(|script| (script.artifact_path.as_str(), script.source_path.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        outputs,
        [
            ("Abc.pex", "src/Bundle.folio"),
            ("Legacy.pex", "src/Legacy.psc"),
            ("zFirst.pex", "src/Bundle.folio"),
        ]
    );
}

#[test]
fn output_keeps_the_root_filename_when_overriding_a_dependency() {
    let mut loaded = test_support::fixture("Scriptname SKY", "sKy");
    test_support::add_declarations(&mut loaded, "api", test_support::declarations());
    let plan = project_plan(&test_support::resolve(&loaded)).unwrap();
    let scripts = &plan.units[0].scripts;
    assert_eq!(scripts.len(), 1);
    assert_eq!(scripts[0].script, "sky");
    assert_eq!(scripts[0].artifact_path, "sKy.pex");
}
