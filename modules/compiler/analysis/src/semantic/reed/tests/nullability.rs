use folio_format_declarations::{DeclarationBundle, decode};

use super::{codes, edit, host, valid};

fn sdk() -> DeclarationBundle {
    decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Actor"},{"name":"Api","members":[
            {"name":"Pick","kind":"function","global":true,"native":true,"return_type":"Actor",
             "parameters":[{"name":"first","ty":"Actor"},{"name":"second","ty":"Actor"}],
             "nullability":{"source":"SDK manual","version":"2.1","result":{"nullable":false},
                 "parameters":{"first":{"nullable":false}}}},
            {"name":"Objects","kind":"function","global":true,"native":true,"return_type":"Actor[]",
             "nullability":{"source":"SDK manual","version":"2.1","result":{"nullable":false,"element_nullable":false}}},
            {"name":"Current","kind":"function","native":true,"return_type":"Actor",
             "nullability":{"source":"SDK manual","version":"2.1","result":{"nullable":false}}}
        ]}]
    }"#).unwrap()
}

#[test]
fn annotated_parameters_and_direct_returns_only_change_reed_callers() {
    let valid_call = "script Test; fn Get(who: Actor): Actor => Api.Pick(who, none);";
    let legacy =
        "ScriptName Legacy\nActor Function Get()\n Return Api.Pick(None, None)\nEndFunction\n";
    let mut project = host(&[valid_call, legacy]);
    project.set_external_declarations(vec![sdk()]);
    valid(&project.view());
    project
        .apply_batch([edit(0, 2, &valid_call.replace("who, none", "none, who"))])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.type-mismatch"]);
    let mut raw = sdk();
    raw.scripts[1].members[0]
        .nullability
        .as_mut()
        .unwrap()
        .version
        .clear();
    project.set_external_declarations(vec![raw]);
    // The same call now accepts None but cannot promise a present result.
    project
        .apply_batch([edit(
            0,
            3,
            "script Test; fn Get(): Actor? => Api.Pick(none, none);",
        )])
        .unwrap();
    valid(&project.view());
    project.apply_batch([edit(0, 4, valid_call)]).unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.type-mismatch"]);
    project.set_external_declarations(vec![sdk()]);
    valid(&project.view());
}

#[test]
fn reference_contracts_do_not_survive_mutable_slots_or_virtual_dispatch() {
    let source = "script Test: Api;
        fn Data(): Actor[] => Api.Objects();
        fn First(): Actor? => Api.Objects()[0];
        fn Direct(): Actor => parent.Current();
        fn Virtual(): Actor? => Current();";
    let mut project = host(&[source]);
    project.set_external_declarations(vec![sdk()]);
    valid(&project.view());
    project
        .apply_batch([edit(0, 2, &source.replace("Actor?", "Actor"))])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.type-mismatch"; 2]);
    let mut changed = sdk();
    changed.scripts[1].members[1]
        .nullability
        .as_mut()
        .unwrap()
        .result
        .as_mut()
        .unwrap()
        .nullable = None;
    project.set_external_declarations(vec![changed]);
    project
        .apply_batch([edit(
            0,
            3,
            "script Test; fn Data(): Actor[] => Api.Objects();",
        )])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.type-mismatch"]);
}
