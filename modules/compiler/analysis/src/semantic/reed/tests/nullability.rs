use folio_format_declarations::{DeclarationBundle, decode};

use super::{codes, edit, host, valid};

#[test]
fn coalescing_assignment_checks_storage_and_merges_the_skipped_path() {
    let code = "script Cache;
        property Item: Cache?;
        var array: Cache[]?;
        fn Ready();
        fn Get(other: Cache, arg: Cache?): Cache {
            var local = arg;
            local ??= other;
            local.Ready();
            other.Item ??= arg;
            array ??= new Cache[2];
            let slots = array else return local;
            slots[0] ??= other;
            var guarded = arg;
            guarded ??= { return local; };
            guarded
        }";
    valid(&host(&[code]).view());
    for (body, error) in [
        ("var x: Cache?; x ??= self;", "reed.uninitialized"),
        ("let x = arg; x ??= self;", "reed.immutable"),
        ("var x = 0; x ??= 1;", "reed.expected-nullable"),
        ("var x = arg; x ??= 1;", "reed.type-mismatch"),
        (
            "var x = arg; x ??= arg; x.Ready();",
            "reed.nullable-receiver",
        ),
        (
            "var n: Int; var x = arg; x ??= { n = 1; self }; n;",
            "reed.uninitialized",
        ),
        (
            "var x = arg; var y = arg; if y != none { x ??= { y = none; self }; y.Ready(); }",
            "reed.nullable-receiver",
        ),
    ] {
        let code = format!("script Cache; fn Ready(); fn Use(arg: Cache?) {{ {body} }}");
        assert_eq!(codes(&host(&[&code]).view(), 0), [error], "{body}");
    }
}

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
