use super::*;
use crate::{TypeInfo, completion_hover};

#[test]
fn guarded_binding_keeps_its_contract_and_reports_the_type_at_the_cursor() {
    let source = "script Demo; fn Use(obj: Demo?): Int { if obj != none { return obj.Value; } return 0; } property Value: Int;";
    let view = sources(&[source]);
    let file = FileId(0);
    let at = source.rfind("obj").unwrap();
    let info = hover(&view, file, at).unwrap();
    assert_eq!(info.declaration, "obj: Demo?");
    let ty = info.type_info.unwrap();
    assert!(matches!(ty, TypeInfo::Here(_)));
    assert_eq!(ty.value(), "Demo");
    let items = completion(view.analysis(), file, at + 1, &|| false).unwrap();
    let item = items.iter().find(|i| i.label == "obj").unwrap();
    assert_eq!(item.detail, "Demo");
    assert_eq!(completion_hover(&view, item).unwrap().type_info, Some(ty));
}

#[test]
fn foreign_return_and_named_argument_are_available_at_the_call_site() {
    let source = "script Demo; fn Get(): Api? => Api.Fetch(count = 2);";
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![folio_format_declarations::decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Api","members":[
            {"name":"Fetch","kind":"function","global":true,"return_type":"Api","parameters":[{"name":"count","ty":"Int"}]}
        ]}]
    }"#).unwrap()]);
    let file = FileId(0);
    host.apply_batch([InputEdit::Upsert {
        file,
        revision: Revision(1),
        source: SourceContent::Text(source.into(), SourceLanguage::Reed),
    }])
    .unwrap();
    let view = IdeSnapshot::new(host.view(), false);
    let at = source.find("Fetch").unwrap();
    let h = hover(&view, file, at).unwrap();
    assert!(h.declaration.starts_with("Api Function Fetch"));
    assert_eq!(h.type_info.unwrap().value(), "Api?");
    let items = completion(view.analysis(), file, at + 1, &|| false).unwrap();
    let item = items.iter().find(|i| i.label == "Fetch").unwrap();
    assert_eq!(
        completion_hover(&view, item)
            .unwrap()
            .type_info
            .unwrap()
            .value(),
        "Api?"
    );
    let param = hover(&view, file, source.find("count").unwrap()).unwrap();
    assert_eq!(param.declaration, "Int count");
    let doc = crate::declaration_document(&view, "Api").unwrap();
    let range = doc.span(param.symbol.as_ref().unwrap()).unwrap();
    assert_eq!(&doc.text[range.start..range.end], "count");
}

#[test]
fn declaration_summary_preserves_constants_permissions_and_inferred_returns() {
    let source = "script Demo; pub const MainCount: Int = 3; export property Remaining: Int = 3 { private set; } fn Size() => 1; fn Read(): Int => Size();";
    let view = sources(&[source]);
    let file = FileId(0);
    let declaration = |name: &str| {
        hover(&view, file, source.find(name).unwrap())
            .unwrap()
            .declaration
    };
    assert!(declaration("MainCount").contains("= 3"));
    assert!(declaration("Remaining").contains("private set"));
    let label = signature_help(&view, file, source.rfind(')').unwrap())
        .unwrap()
        .label;
    assert_eq!(label, "fn Size(): Int");
    assert_eq!(label, declaration("Size"));
}
