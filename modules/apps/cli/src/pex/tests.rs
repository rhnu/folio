use clap::Parser;
use folio_format_pex::{PexFile, PexFunction, PexMemberKind, PexObject, PexState};

use super::{Action, OutputFormat, Record, Reports, select::Selection};
use crate::{Cli, ProjectCommand};

#[test]
fn the_search_pattern_is_distinct_from_the_member_scope() {
    let base = [
        "folio",
        "pex",
        "find",
        "Example.bsa",
        "loose",
        "--member",
        "Scene.OnUpdate",
    ];
    assert!(Cli::try_parse_from(base).is_err());
    let parse = |extra: &[&str]| Cli::try_parse_from(base.into_iter().chain(extra.iter().copied()));
    assert!(parse(&["--opcode", "JMP", "--call", "Run"]).is_err());
    let cli = parse(&["--constant", "-5", "--format", "json"]).unwrap();
    let Some(ProjectCommand::Pex(args)) = cli.command else {
        panic!("expected a PEX command")
    };
    assert!(matches!(args.format, OutputFormat::Json));
    assert!(matches!(args.action, Action::Find { .. }));
}

#[test]
fn report_preserves_partial_results_and_returns_failure() {
    let mut buffer = Vec::new();
    let mut reports = Reports::new(&mut buffer, OutputFormat::Json);
    let mut first = Record {
        source: "a.pex".into(),
        ..Record::default()
    };
    first.warn("debug", "unresolved line table");
    reports.push(&first).unwrap();
    let second = Record {
        source: "b.pex".into(),
        errors: vec!["truncated".into()],
        ..Record::default()
    };
    reports.push(&second).unwrap();
    assert_eq!(reports.finish().unwrap(), std::process::ExitCode::from(2));
    let doc: serde_json::Value = serde_json::from_slice(&buffer).unwrap();
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["items"][0]["source"], "a.pex");
    assert_eq!(doc["items"][1]["errors"][0], "truncated");
    assert_eq!(
        doc["summary"],
        serde_json::json!({"items":2,"failed":1,"warnings":1})
    );
}

#[test]
fn searches_count_every_source_but_only_print_hits_and_diagnostics() {
    let render = |format| {
        let mut buffer = Vec::new();
        let mut reports = Reports::new(&mut buffer, format);
        for (source, matches) in [("quiet.pex", 0), ("found.pex", 2), ("flagged.pex", 0)] {
            let mut row = Record {
                source: source.into(),
                matches: Some(matches),
                ..Record::default()
            };
            if source == "flagged.pex" {
                row.warn("debug", "unknown line");
            }
            reports.push(&row).unwrap();
        }
        assert_eq!(reports.finish().unwrap(), std::process::ExitCode::SUCCESS);
        String::from_utf8(buffer).unwrap()
    };
    let summary = render(OutputFormat::Text);
    assert!(!summary.contains("quiet.pex"));
    assert!(summary.contains("found.pex") && summary.contains("flagged.pex"));
    let data: serde_json::Value = serde_json::from_str(&render(OutputFormat::Json)).unwrap();
    assert_eq!(data["items"].as_array().unwrap().len(), 3);
    assert_eq!(data["summary"]["matched_items"], 1);
    assert_eq!(data["summary"]["matches"], 2);
}

#[test]
fn text_warnings_locate_the_input_and_field_when_comparing_versions() {
    let mut buffer = Vec::new();
    let mut reports = Reports::new(&mut buffer, OutputFormat::Text);
    let row = Record {
        source: "left.pex -> right.pex".into(),
        warnings: vec![serde_json::json!({
            "source": "right.pex", "code": "legacy_text", "offset": 42, "message": "legacy string"
        })],
        ..Record::default()
    };
    reports.push(&row).unwrap();
    assert_eq!(reports.finish().unwrap(), std::process::ExitCode::SUCCESS);
    let text = String::from_utf8(buffer).unwrap();
    let warning = text
        .lines()
        .find(|line| line.contains("legacy string"))
        .unwrap();
    assert!(warning.contains("right.pex"));
    assert!(warning.contains("0x2A"));
}

#[test]
fn an_unqualified_update_cannot_silently_select_the_wrong_state() {
    let mut file = PexFile::default();
    let empty = file.intern("").unwrap();
    let name = file.intern("Host").unwrap();
    let call = PexFunction {
        name: file.intern("OnUpdate").unwrap(),
        return_type_name: file.intern("None").unwrap(),
        documentation_string: empty,
        user_flags: 0,
        is_global: false,
        is_native: false,
        parameters: vec![],
        locals: vec![],
        instructions: vec![],
    };
    let states = ["", "Active", "Scene"]
        .into_iter()
        .map(|state| PexState {
            name: file.intern(state).unwrap(),
            functions: vec![call.clone()],
        })
        .collect();
    file.objects.push(PexObject {
        name,
        parent_class_name: empty,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: empty,
        variables: vec![],
        properties: vec![],
        states,
    });
    let select = |member: &str| {
        Selection {
            member: Some(member.into()),
            ..Selection::default()
        }
        .single(&file)
    };
    assert!(select("OnUpdate").is_err());
    for (query, state) in [
        (".OnUpdate", 0),
        ("active.onupdate", 1),
        ("Scene.OnUpdate", 2),
    ] {
        let (_, Some(id)) = select(query).unwrap() else {
            panic!("expected one member")
        };
        assert_eq!(id.kind, PexMemberKind::State { state, function: 0 });
    }
}
