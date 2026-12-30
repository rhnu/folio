use std::collections::BTreeMap;

use folio_analysis::{AnalysisHost, InputEdit, SourceContent, SourceLanguage};
use folio_source::{FileId, Revision};

use crate::{
    IdeSnapshot, completion, definition, document_symbols, hover, prepare_rename, references,
    rename, semantic_tokens, signature_help, syntax_outline,
};

mod language;
mod outline;
mod presentation;

#[test]
fn enum_variants_keep_their_definition_and_type_through_aliases() {
    let api = "module API; pub enum Mode: Int { Auto = 0, Manual = 1 }";
    let client = "script Panel; import API.Mode as Setting;
        fn IsManual(mode: Setting): Bool => match mode {
            Setting.Auto => false,
            Setting.Manual => true,
        };";
    let view = sources(&[api, client]);
    let file = FileId(1);
    let at = client.find("Auto").unwrap();
    let outline = document_symbols(&view, FileId(0));
    let group = &outline[0].children[0];
    assert_eq!(group.name, "Mode");
    assert_eq!(group.children[0].name, "Auto");
    assert_eq!(
        definition(&view, file, at).unwrap().range,
        group.children[0].selection_range
    );
    let token = semantic_tokens(&view, file);
    for (needle, kind) in [
        ("Setting)", crate::SemanticTokenKind::Enum),
        ("Setting.Auto", crate::SemanticTokenKind::Enum),
        ("Auto", crate::SemanticTokenKind::EnumMember),
    ] {
        let start = client.find(needle).unwrap();
        assert!(
            token
                .iter()
                .any(|t| t.range.start == start && t.kind == kind),
            "{needle}"
        );
    }
    let options = completion(view.analysis(), file, at, &|| false).unwrap();
    let auto = options.iter().find(|item| item.label == "Auto").unwrap();
    let info = hover(&view, file, at).unwrap();
    assert_eq!(info.declaration, "Auto = 0");
    assert_eq!(
        crate::completion_hover(&view, auto).unwrap().declaration,
        info.declaration
    );
    assert_eq!(rename(&view, file, at, "Automatic").unwrap().len(), 2);
    assert_eq!(
        rename(&view, FileId(0), api.find("Mode").unwrap(), "Option")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn typed_form_hover_and_navigation_show_the_record_and_nullable_read() {
    let sdk = "script Form {} script Spell : Form { pub fn Use() {} }
        script Game { export global native fn GetFormFromFile(id: Int, plugin: String): Form?; }";
    let client = r#"script Panel;
        form Shield: Spell = "Magic.esp" @ 0x801;
        form Reward: Form = "Magic.esp" @ 0x802;
        fn Item(): Form? => Reward;
        fn Test() { Shield?.Use(); }
        fn Cast(): Spell? => Shield;"#;
    let view = sources(&[sdk, client]);
    let file = FileId(1);
    let at = client.rfind("Shield").unwrap();
    let declaration = definition(&view, file, at).unwrap();
    assert_eq!(declaration.range.start, client.find("Shield").unwrap());
    let info = hover(&view, file, at).unwrap();
    assert_eq!(
        info.declaration,
        r#"form Shield: Spell = "Magic.esp" @ 0x801"#
    );
    assert!(
        matches!(info.type_info, Some(crate::TypeInfo::Read(ref ty)) if crate::display_type(ty) == "Spell?")
    );
    assert!(
        semantic_tokens(&view, file)
            .iter()
            .any(|t| t.range.start == at && t.readonly)
    );
    let items = completion(view.analysis(), file, client.find("Use").unwrap(), &|| {
        false
    })
    .unwrap();
    assert!(items.iter().any(|item| item.label == "Use"));
    assert!(signature_help(&view, file, at).is_none());
    assert!(signature_help(&view, file, client.rfind("Reward").unwrap()).is_none());
    let range = folio_source::TextRange {
        start: 0,
        end: client.len(),
    };
    assert_eq!(crate::parameter_hints(view.analysis(), file, range), []);
    assert_eq!(rename(&view, file, at, "Ward").unwrap().len(), 3);
}

fn sources(roots: &[&str]) -> IdeSnapshot {
    project(roots.iter().map(|source| (*source, SourceLanguage::Reed)))
}

#[test]
fn qualified_state_names_distinguish_owners_and_properties() {
    let lifecycle = "script Lifecycle;
        import Listener as Events;
        state Active {}
        export property Active: Bool => GetState() == stateof(Active);
        fn Install() { let a = stateof(Listener.Active); let b = stateof(Events.Active); }";
    let listener = "script Listener; state Active {} state Busy {} export property Active: Bool;";
    let view = sources(&[lifecycle, listener]);
    let file = FileId(0);
    let at = lifecycle.find("Listener.Active").unwrap() + "Listener.".len();
    let labels = completion(view.analysis(), file, at, &|| false)
        .unwrap()
        .into_iter()
        .map(|item| item.label)
        .collect::<Vec<_>>();
    assert_eq!(labels, ["Active", "Busy"]);
    let definition = definition(&view, file, at).unwrap();
    assert_eq!(definition.file, FileId(1));
    assert_eq!(definition.range.start, listener.find("Active").unwrap());
    let edits = rename(&view, file, at, "Listening").unwrap();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[0].span.range.start, at);
    assert_eq!(
        edits[1].span.range.start,
        lifecycle.rfind("Active").unwrap()
    );
    assert_eq!(edits[2].span, definition);
}

#[test]
fn runtime_names_offer_only_matching_declarations_and_track_renames_across_states() {
    let primary = r#"script Listener;
        export event OnSignal(tag: String) {}
        export fn Refresh() {}
        export global fn StaticCallback() {}
        pub fn Internal() {}
        event OnInit() {}
        fn Register() {
            let name = nameof(/* callback */ OnSignal);
            let target = stateof(Ready);
            let literal = "OnSignal";
        }"#;
    let part = "impl Listener;
        state Ready { event OnSignal(tag: String) { let text = tag; } }
        state Idle {}";
    let other = "impl Listener; state Ready { fn Refresh() {} }";
    let view = sources(&[primary, part, other]);
    let file = FileId(0);
    let callback = primary.find("OnSignal)").unwrap();
    let state = primary.find("Ready)").unwrap();
    let labels = |byte| {
        completion(view.analysis(), file, byte, &|| false)
            .unwrap()
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(callback), ["OnInit", "OnSignal", "Refresh"]);
    assert_eq!(labels(state), ["Idle", "Ready"]);
    assert_eq!(
        definition(&view, file, callback).unwrap().range.start,
        primary.find("OnSignal").unwrap()
    );
    assert_eq!(definition(&view, file, state).unwrap().file, FileId(1));
    assert_eq!(
        hover(&view, file, state).unwrap().declaration,
        "state Ready"
    );
    let callback_edits = rename(&view, file, callback, "OnMessage").unwrap();
    assert_eq!(callback_edits.len(), 3);
    assert_eq!(callback_edits[1].span.range.start, callback);
    assert_eq!(
        callback_edits[2].span.range.start,
        part.find("OnSignal").unwrap()
    );
    let state_edits = rename(&view, file, state, "Listening").unwrap();
    assert_eq!(state_edits.len(), 3);
    assert_eq!(state_edits[2].span.file, FileId(2));
    assert!(rename(&view, file, state, "Idle").is_err());
    assert!(prepare_rename(&view, file, primary.find("OnInit").unwrap()).is_err());
    assert!(prepare_rename(&view, FileId(1), part.find("OnSignal").unwrap()).is_err());
}

#[test]
fn iteration_completion_and_interpolation_references_follow_the_source_scope() {
    let source = r#"script S; fn Run(values: Int[], count: Int) {
        for (i, value) in values.rev() { let msg = $"item {i}: {value}"; }
        for k in 0..count { let size = values.Length; }
        for j in (0..count).rev() {}
    }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let labels = |at| {
        completion(view.analysis(), file, at, &|| false)
            .unwrap()
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };
    for (at, expected) in [
        (source.find("rev").unwrap(), "rev"),
        (source.rfind("rev").unwrap(), "rev"),
        (source.find("..count").unwrap() + 4, "count"),
        (source.find("{value}").unwrap() + 4, "value"),
    ] {
        assert!(
            labels(at).iter().any(|label| label == expected),
            "{expected} at {at}"
        );
    }
    assert_eq!(
        labels(source.find("item").unwrap() + 1),
        Vec::<String>::new()
    );
    let outside = labels(source.find("Length").unwrap());
    assert!(!outside.iter().any(|label| label == "rev"));
    let use_site = source.find("{value}").unwrap() + 1;
    let edits = rename(&view, file, use_site, "amount").unwrap();
    assert_eq!(edits.len(), 2);
    assert!(
        semantic_tokens(&view, file)
            .iter()
            .any(|token| token.readonly
                && token.declaration
                && token.range.start == source.find("value)").unwrap())
    );
}

fn project<'a>(sources: impl IntoIterator<Item = (&'a str, SourceLanguage)>) -> IdeSnapshot {
    let mut host = AnalysisHost::new();
    host.apply_batch(
        sources
            .into_iter()
            .enumerate()
            .map(|(i, (text, language))| InputEdit::Upsert {
                file: FileId(u32::try_from(i).unwrap()),
                revision: Revision(1),
                source: SourceContent::Text(text.into(), language),
            }),
    )
    .unwrap();
    IdeSnapshot::new(host.view(), false)
}

#[test]
fn pattern_declarations_have_local_hover_and_success_scopes() {
    let source = "script S; fn Read(input: S[]?): S? {
        let [.., item] = input else { return none; };
        if let found = item { found } else { item }
    }";
    let view = sources(&[source]);
    let file = FileId(0);
    let found = source.rfind("found").unwrap();
    let fallback = source.rfind("item").unwrap();
    let visible = |at| {
        completion(view.analysis(), file, at, &|| false)
            .unwrap()
            .iter()
            .any(|item| item.label == "found")
    };
    assert!(visible(found));
    assert!(!visible(fallback));
    assert_eq!(hover(&view, file, found).unwrap().declaration, "let found");
    assert_eq!(
        hover(&view, file, fallback).unwrap().declaration,
        "let [.., item]"
    );
    assert_eq!(rename(&view, file, fallback, "slot").unwrap().len(), 3);
    let tokens = semantic_tokens(&view, file);
    for name in ["item", "found"] {
        assert!(tokens.iter().any(|token| token.readonly
            && token.declaration
            && token.range.start == source.find(name).unwrap()));
    }
}

#[test]
fn physical_outline_tracks_impl_module_state_and_accessor_scopes() {
    let source = "script A { property Total: Int { private set; } }\nimpl A { state Busy { event OnInit() {} } }\nmodule Math { pub fn Next(x: Int): Int => x + 1; }";
    let outline = syntax_outline(source, SourceLanguage::Reed);
    assert_eq!(outline.len(), 3);
    assert_eq!(outline[0].children[0].children[0].name, "set");
    assert_eq!(outline[1].children[0].children[0].name, "OnInit");
    assert_eq!(outline[2].children[0].name, "Next");
    let view = sources(&[source]);
    assert_eq!(document_symbols(&view, FileId(0)), outline);
}

#[test]
fn different_owners_in_an_impl_file_navigate_to_their_own_primary_declaration() {
    let main = "script A { var count: Int = 2; } script B { var count: Int = 3; }";
    let parts = "impl A { fn Read(): Int => count; } impl B { fn Read(): Int => count; }";
    let view = sources(&[main, parts]);
    let file = FileId(1);
    let at = parts.rfind("count").unwrap();
    let def = definition(&view, file, at).unwrap();
    assert_eq!(def.file, FileId(0));
    assert_eq!(def.range.start, main.rfind("count").unwrap());
    let spans = references(&view, file, at, true);
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0], def);
    assert_eq!(spans[1].range.start, at);
    assert_eq!(
        hover(&view, file, at).unwrap().owner_script.as_deref(),
        Some("B")
    );
    assert_eq!(
        prepare_rename(&view, file, at).unwrap().placeholder,
        "count"
    );
    let edits = rename(&view, file, at, "remaining").unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].span, def);
    assert_eq!(edits[1].span.range.start, at);
    let tokens = semantic_tokens(&view, file);
    assert!(tokens.iter().any(|t| t.range.start == at));
    assert!(
        tokens
            .iter()
            .all(|t| parts.get(t.range.start..t.range.end).is_some())
    );
}

#[test]
fn a_changed_definition_location_invalidates_uses_in_other_parts() {
    let primary = "script Counter { property Value: Int = 0; }";
    let part = "impl Counter; fn Read(): Int => Value;";
    let view = sources(&[primary, part]);
    let at = part.find("Value").unwrap();
    let before = crate::source_declaration(&view, FileId(1), at).unwrap();
    let replacement = format!("// moved\n{primary}");
    let next = view
        .preview(BTreeMap::from([(FileId(0), replacement.clone().into())]))
        .unwrap();
    let after = crate::source_declaration(&next, FileId(1), at).unwrap();
    assert_eq!(before.range.start, primary.find("Value").unwrap());
    assert_eq!(after.range.start, replacement.find("Value").unwrap());
}

#[test]
fn aliases_navigate_to_the_module_and_keep_their_local_spelling() {
    let module = "module Math; pub fn Twice(value: Int): Int => value * 2;";
    let source = "script A { import Math.Twice as Double; fn Read(): Int => Double(4); }";
    let view = sources(&[module, source]);
    let at = source.rfind("Double").unwrap();
    let def = crate::source_declaration(&view, FileId(1), at).unwrap();
    assert_eq!(def.file, FileId(0));
    assert_eq!(def.range.start, module.find("Twice").unwrap());
    let label = hover(&view, FileId(1), at).unwrap().declaration;
    assert!(label.contains("Twice(value: Int)"));
    let signature = signature_help(&view, FileId(1), source.find('4').unwrap()).unwrap();
    assert_eq!(signature.parameters, ["value: Int"]);
    assert!(signature.label.contains("Twice("));
    let candidates = completion(view.analysis(), FileId(1), at + 2, &|| false).unwrap();
    assert!(candidates.iter().any(|c| c.label == "Double"));
}

#[test]
fn completion_filters_private_members_and_respects_case() {
    let primary = "script Meter { fn Secret(): Int => 1; pub fn Show(): Int => 2; }";
    let caller = "script User; fn Read(target: Meter): Int => target.Show();";
    let view = sources(&[primary, caller]);
    let at = caller.find("Show").unwrap();
    let names = completion(view.analysis(), FileId(1), at, &|| false).unwrap();
    assert!(names.iter().any(|c| c.label == "Show"));
    assert!(names.iter().all(|c| c.label != "Secret"));
    let other = caller.replace("Show", "show");
    let edited = view
        .preview(BTreeMap::from([(FileId(1), other.into())]))
        .unwrap();
    let wrong_case = completion(edited.analysis(), FileId(1), at + 2, &|| false).unwrap();
    assert!(wrong_case.iter().all(|c| c.label != "Show"));
}

#[test]
fn uppercase_self_alias_completes_globals_while_self_navigates_to_the_script() {
    let api = "script Api; pub global fn Get(): Int => 1; pub fn GetOther(): Int => 2;";
    let source = "script A; import Api as Self; var Field: Int = 0; fn Read(): Int => Self.Get() + self.Field;";
    let view = sources(&[api, source]);
    let file = FileId(1);
    let at = source.find("Get()").unwrap() + 1;
    let candidates = completion(view.analysis(), file, at, &|| false).unwrap();
    assert_eq!(
        candidates
            .into_iter()
            .map(|candidate| candidate.label)
            .collect::<Vec<_>>(),
        ["Get"]
    );
    let instance = source.find("self.").unwrap();
    let declaration = definition(&view, file, instance).unwrap();
    assert_eq!(declaration.range.start, source.find("A;").unwrap());
    assert!(
        references(&view, file, declaration.range.start, false)
            .iter()
            .any(|span| span.range.start == instance)
    );
}

#[test]
fn papyrus_can_only_complete_the_exported_surface_and_navigates_to_the_impl() {
    let root = "script Meter { pub global fn Secret(): Int => 9; }";
    let part = "impl Meter; export global fn Echo(value: Int): Int => value;";
    let user = "ScriptName Client\nInt Function Read()\n Return Meter.Echo(7)\nEndFunction\n";
    let view = project([
        (root, SourceLanguage::Reed),
        (part, SourceLanguage::Reed),
        (
            user,
            SourceLanguage::Papyrus(folio_papyrus::PapyrusDialect::Skyrim),
        ),
    ]);
    let file = FileId(2);
    let at = user.find("Echo").unwrap();
    let names = completion(view.analysis(), file, at, &|| false).unwrap();
    assert!(names.iter().any(|c| c.label == "Echo"));
    assert!(names.iter().all(|c| c.label != "Secret"));
    let location = crate::source_declaration(&view, file, at).unwrap();
    assert_eq!(location.file, FileId(1));
    assert_eq!(location.range.start, part.find("Echo").unwrap());
    let declaration = hover(&view, file, at).unwrap().declaration;
    assert!(declaration.contains("fn Echo(value: Int)"));
    let edits = rename(&view, file, at, "Repeat").unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].span, location);
    assert_eq!(edits[1].span.range.start, at);
}

#[test]
fn rename_keeps_distinct_case_and_preserves_an_import_alias() {
    let root = "module Tools { pub fn Add(x: Int): Int => x + 1; pub fn add(x: Int): Int => x; }";
    let user = "script Meter; import Tools.Add as Next; fn Read(): Int => Next(Tools.add(2));";
    let same = "script Client; import Tools.Add as Add; fn Use(): Int => Add(Tools.Add(1));";
    let view = sources(&[root, user, same]);
    for at in [same.find("Add;").unwrap(), same.find("Add(Tools").unwrap()] {
        assert_eq!(
            prepare_rename(&view, FileId(2), at),
            Err(crate::RenameError::UnsupportedSymbol)
        );
    }
    let edits = rename(&view, FileId(0), root.find("Add").unwrap(), "Increment").unwrap();
    assert_eq!(edits.len(), 4);
    assert_eq!(edits[0].span.range.start, root.find("Add").unwrap());
    assert_eq!(edits[1].span.range.start, user.find("Add").unwrap());
    assert_eq!(edits[1].span.file, FileId(1));
    assert_eq!(edits[2].span.range.start, same.find("Add").unwrap());
    assert_eq!(edits[3].span.range.start, same.rfind("Add").unwrap());
}

#[test]
fn papyrus_completion_checks_the_exported_accessor_at_the_cursor() {
    let api = "script Meter { export property Count: Int { private set; } export property Change: Int { private get; } export property Cost: Int; }";
    let user = "ScriptName User\nFunction Use(Meter obj)\n Int n = obj.Cost\n obj.Cost = n\n obj.Cost += n\nEndFunction\n";
    let view = project([
        (api, SourceLanguage::Reed),
        (
            user,
            SourceLanguage::Papyrus(folio_papyrus::PapyrusDialect::Skyrim),
        ),
    ]);
    let names = |part: &str| {
        let at = user.find(part).unwrap() + 1;
        completion(view.analysis(), FileId(1), at, &|| false)
            .unwrap()
            .into_iter()
            .map(|item| item.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(names("Cost\n"), ["Cost", "Count"]);
    assert_eq!(names("Cost ="), ["Change", "Cost"]);
    assert_eq!(names("Cost +="), ["Cost"]);
}

#[test]
fn replacing_a_module_by_a_script_reindexes_the_same_name_and_range() {
    let mut host = AnalysisHost::new();
    let file = FileId(0);
    host.apply_batch([InputEdit::Upsert {
        file,
        revision: Revision(1),
        source: SourceContent::Text("module     A;".into(), SourceLanguage::Reed),
    }])
    .unwrap();
    let old = IdeSnapshot::new(host.view(), false);
    let script = folio_hir::Symbol::Script("A".into());
    assert!(crate::definition_of(&old, &script).is_none());
    host.upsert(
        file,
        Revision(2),
        "ScriptName A\n".into(),
        folio_papyrus::PapyrusDialect::Skyrim,
    )
    .unwrap();
    let current = host.view();
    current.hir(file).unwrap();
    let next = IdeSnapshot::with_previous(current, false, Some(&old));
    assert_eq!(crate::definition_of(&next, &script).unwrap().file, file);
}

#[test]
fn array_operations_keep_their_receiver_type_for_hover() {
    let source = "script User; fn Search(arr: Int[]): Int => arr.Find(arr.Length);";
    let view = sources(&[source]);
    let find = hover(&view, FileId(0), source.find("Find").unwrap()).unwrap();
    let length = hover(&view, FileId(0), source.find("Length").unwrap()).unwrap();
    assert!(find.declaration.contains("akElement: Int"));
    assert!(length.declaration.contains("Length"));
}

#[test]
fn object_array_search_shows_nullable_elements_only_in_reed() {
    let reed = "script Actor;
        fn Search(a: Actor[]): Int => a.RFind(none);
        fn First(a: Actor[]?): Int => a?.Find(none) ?? -1;";
    let papyrus =
        "ScriptName Search\nInt Function Run(Actor[] a)\n Return a.Find(None)\nEndFunction\n";
    let view = project([
        (reed, SourceLanguage::Reed),
        (papyrus, SourceLanguage::default()),
    ]);
    for (file, source, method, element) in [
        (FileId(0), reed, "RFind", "akElement: Actor?"),
        (FileId(0), reed, "Find", "akElement: Actor?"),
        (FileId(1), papyrus, "Find", "Actor akElement"),
    ] {
        let at = source.find(&format!(".{method}(")).unwrap() + 1;
        let info = hover(&view, file, at).unwrap();
        assert!(info.declaration.contains(element), "{info:?}");
        let help = signature_help(&view, file, at + method.len() + 1).unwrap();
        assert_eq!(help.parameters[0], element);
        assert!(help.label.contains(element));
        let items = completion(&view.analysis, file, at, &|| false).unwrap();
        let item = items.iter().find(|item| item.label == method).unwrap();
        let detail = crate::completion_hover(&view, item).unwrap();
        assert!(detail.declaration.contains(element), "{detail:?}");
    }
}

#[test]
fn module_calls_into_the_sdk_show_the_original_external_parameters() {
    let source = "module Tools; pub fn Read(): Int => Api.Echo(7);";
    let mut host = AnalysisHost::new();
    let bundle = folio_format_declarations::decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Api","members":[
            {"name":"Echo","kind":"function","global":true,"return_type":"Int","parameters":[{"name":"value","ty":"Int"}]}
        ]}]
    }"#).unwrap();
    host.set_external_declarations(vec![bundle]);
    let file = FileId(0);
    host.apply_batch([InputEdit::Upsert {
        file,
        revision: Revision(1),
        source: SourceContent::Text(source.into(), SourceLanguage::Reed),
    }])
    .unwrap();
    let view = IdeSnapshot::new(host.view(), false);
    let call = source.find("Echo").unwrap();
    assert!(
        semantic_tokens(&view, file)
            .iter()
            .any(|token| token.range.start == call
                && token.kind == crate::SemanticTokenKind::Function)
    );
    let signature = signature_help(&view, file, source.find('7').unwrap()).unwrap();
    assert!(signature.label.contains("Echo"));
    assert_eq!(signature.parameters, ["Int value"]);
    let hints = crate::parameter_hints(
        view.analysis(),
        file,
        folio_source::TextRange {
            start: 0,
            end: source.len(),
        },
    );
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].label, "value:");
}

#[test]
fn reed_labels_refer_to_parameters_of_papyrus_source_declarations() {
    let api = "ScriptName Api\nInt Function Echo(Int value) Global\n Return value\nEndFunction\n";
    let user = "script User; fn Read(): Int => Api.Echo(value = 3);";
    let view = project([
        (
            api,
            SourceLanguage::Papyrus(folio_papyrus::PapyrusDialect::Skyrim),
        ),
        (user, SourceLanguage::Reed),
    ]);
    let file = FileId(1);
    let at = user.find("value").unwrap();
    let definition = crate::source_declaration(&view, file, at).unwrap();
    assert_eq!(definition.file, FileId(0));
    assert_eq!(definition.range.start, api.find("value").unwrap());
    assert_eq!(references(&view, file, at, true).len(), 3);
    let edits = rename(&view, file, at, "count").unwrap();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[2].span.range.start, at);
}

#[test]
fn nullable_types_and_none_are_displayed_in_reed_spelling() {
    let source = "script User; fn Choose(target: User? = none): User? => target;";
    let view = sources(&[source]);
    let at = source.rfind("target").unwrap();
    let declaration = hover(&view, FileId(0), at).unwrap();
    assert_eq!(declaration.declaration, "target: User? = none");
    let names = completion(view.analysis(), FileId(0), at + 1, &|| false).unwrap();
    assert!(
        names
            .iter()
            .any(|n| n.label == "target" && n.detail == "User?")
    );
}

#[test]
fn parameters_distinguished_by_case_keep_their_source_labels_and_bindings() {
    let source = "script User; fn Combine(x: Int, X: Int): Int => x + X; fn Read(): Int => Combine(X = 3, x = 2);";
    let view = sources(&[source]);
    let file = FileId(0);
    let upper = source.rfind("X =").unwrap();
    let lower = source.rfind("x =").unwrap();
    let at = crate::source_declaration(&view, file, upper).unwrap();
    assert_eq!(at.range.start, source.find("X:").unwrap());
    assert_eq!(references(&view, file, upper, true).len(), 3);
    let signature = signature_help(&view, file, upper).unwrap();
    assert_eq!(signature.parameters, ["x: Int", "X: Int"]);
    assert_eq!(signature.active_parameter, 1);
    let edits = rename(&view, file, lower, "first").unwrap();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[2].span.range.start, lower);
}
