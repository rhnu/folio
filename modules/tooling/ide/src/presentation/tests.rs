use folio_analysis::AnalysisHost;
use folio_format_declarations::{
    DeclarationBundle, Member, MemberData, Origin, Parameter, ParameterDefault, Script,
};

use super::*;
use crate::tests::{file, project};

fn external() -> IdeSnapshot {
    let member = Member {
        name: "Work".into(),
        documentation: Some("Performs work.".into()),
        nullability: None,
        flags: vec!["Global".into(), "Hidden".into()],
        data: MemberData::UnknownCallable {
            return_type: Some("Int".into()),
            global: true,
            native: false,
            parameters: vec![Parameter {
                name: "amount".into(),
                ty: "Int".into(),
                default: ParameterDefault::Unknown,
            }],
        },
    };
    let bundle = DeclarationBundle {
        format: folio_format_declarations::FORMAT.into(),
        schema: folio_format_declarations::SCHEMA_VERSION,
        profile: folio_papyrus::PapyrusDialect::Skyrim
            .declaration_profile()
            .into(),
        origin: Origin {
            source: "Synthetic API".into(),
            input_digest: None,
        },
        scripts: vec![Script {
            name: "Api".into(),
            documentation: Some("API documentation.".into()),
            parent: None,
            is_native: false,
            flags: Vec::new(),
            imports: Vec::new(),
            members: vec![member],
            states: Vec::new(),
            source: None,
        }],
    };
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![bundle]);
    IdeSnapshot::new(host.view(), false)
}

#[test]
fn generated_documents_expose_state_names_and_explain_sdk_reference_guarantees() {
    let bundle = folio_format_declarations::decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Api","states":[{"name":"Ready","auto":true}],"members":[
            {"name":"Objects","kind":"function","native":true,"return_type":"Api[]",
             "nullability":{"source":"SDK guide","version":"2.1","result":{"nullable":false,"element_nullable":false}}}
        ]}]
    }"#).unwrap();
    let doc = render_document(&bundle.scripts[0], PapyrusDialect::Skyrim);
    let symbol = Symbol::State {
        script: "Api".into(),
        name: "Ready".into(),
    };
    let range = doc.span(&symbol).unwrap();
    assert_eq!(&doc.text()[range.start..range.end], "Ready");
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![bundle]);
    let view = IdeSnapshot::new(host.view(), false);
    assert_eq!(
        hover_symbol(&view, &symbol).unwrap().declaration,
        "Auto State Ready"
    );
    let symbol = doc.symbol_at(doc.text().find("Objects").unwrap()).unwrap();
    let info = hover_symbol(&view, &symbol).unwrap();
    assert!(
        info.details
            .iter()
            .any(|d| d.contains("SDK guide") && d.contains("2.1"))
    );
    assert!(
        info.details
            .iter()
            .any(|d| d.contains("mutable object slots"))
    );
}

#[test]
fn source_hover_preserves_defaults_flags_docs_and_excludes_body() {
    let text = "Scriptname Example\nInt Function Work(Int amount = 2)\n{Does useful work.}\n Return amount\nEndFunction\nFunction Use()\n Int value = Work()\nEndFunction\n";
    let view = project(&[("Example", text)]);
    let file = file(&view, "Example");
    let hover = crate::hover(&view, file, text.rfind("Work").unwrap()).unwrap();
    assert!(hover.declaration.contains("amount = 2"));
    assert!(!hover.declaration.contains("Return"));
    assert_eq!(hover.documentation.as_deref(), Some("Does useful work."));
    assert!(hover.span.is_some());
}

#[test]
fn external_hover_never_claims_source_location_or_unknown_callable_kind() {
    let view = external();
    let hover = hover_symbol(
        &view,
        &Symbol::Member {
            namespace: folio_hir::MemberNamespace::Callable,
            script: "Api".into(),
            name: "Work".into(),
        },
    )
    .unwrap();
    assert!(hover.span.is_none());
    assert!(hover.declaration.contains("Callable Work"));
    assert!(!hover.declaration.contains("Function"));
    assert_eq!(hover.documentation.as_deref(), Some("Performs work."));
    assert_eq!(hover.details.len(), 2);
    assert_eq!(hover.declaration.matches("Global").count(), 1);
}

#[test]
fn external_manual_property_hover_includes_known_accessor_shapes() {
    let mut view = external();
    let mut bundle = view.analysis.external_declarations()[0].as_ref().clone();
    bundle.scripts[0].members.push(Member {
        name: "Count".into(),
        documentation: None,
        nullability: None,
        flags: Vec::new(),
        data: MemberData::Property {
            ty: "Int".into(),
            access: folio_format_declarations::PropertyAccess::Manual {
                readable: true,
                writable: true,
            },
            initial_literal: None,
        },
    });
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![bundle]);
    view = IdeSnapshot::new(host.view(), false);
    let hover = hover_symbol(
        &view,
        &Symbol::Member {
            namespace: folio_hir::MemberNamespace::Property,
            script: "Api".into(),
            name: "Count".into(),
        },
    )
    .unwrap();
    assert!(hover.declaration.contains("Int Function Get()"));
    assert!(hover.declaration.contains("Function Set(Int value)"));
    assert!(hover.declaration.ends_with("EndProperty"));
}

#[test]
fn virtual_declarations_retain_exact_name_ranges_for_unknown_callable() {
    let view = external();
    let document = view
        .declaration_document("Api", PapyrusDialect::Skyrim)
        .unwrap();
    assert_eq!(document.declarations.len(), 3);
    for (symbol, range) in &document.declarations {
        assert_eq!(
            &document.text()[range.start..range.end],
            crate::navigation::name(symbol)
        );
    }
    assert!(document.text().contains("; Int Callable Work"));
    assert!(document.text().contains("Default for amount is unknown"));
    assert!(!document.text().contains("EndFunction"));
    let at = document.text().find("Work").unwrap() + 1;
    let (hover, range) = document.hover(&view, at).unwrap();
    assert_eq!(&document.text()[range.start..range.end], "Work");
    assert_eq!(hover.documentation.as_deref(), Some("Performs work."));
    assert_eq!(hover.symbol, document.symbol_at(at));
}

#[test]
fn external_signature_reports_unknown_kind_and_default_even_without_source() {
    let text = "ScriptName User\nFunction Use()\n Int result = Api.Work(7)\nEndFunction\n";
    let bundle = external().analysis.external_declarations()[0]
        .as_ref()
        .clone();
    let (view, file) = crate::tests::with_declarations(text, vec![bundle]);
    let help = crate::signature_help(&view, file, text.find('7').unwrap()).unwrap();
    assert!(help.label.contains("Callable Work"));
    assert_eq!(help.parameters, ["Int amount = ?"]);
    assert!(help.label.contains(&help.parameters[0]));
    assert!(
        help.documentation
            .unwrap()
            .contains("Defaults not recoverable")
    );
}

#[test]
fn external_hover_folds_ascii_only_and_distinguishes_member_namespaces() {
    let view = external();
    let mut bundle = view.analysis.external_declarations()[0].as_ref().clone();
    bundle.scripts[0].members[0].name = "\u{212a}ept".into();
    bundle.scripts[0].members.push(Member {
        name: "Kept".into(),
        documentation: None,
        nullability: None,
        flags: Vec::new(),
        data: MemberData::Property {
            ty: "Bool".into(),
            access: folio_format_declarations::PropertyAccess::Auto,
            initial_literal: None,
        },
    });
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![bundle]);
    let view = IdeSnapshot::new(host.view(), false);
    for (namespace, name, expected) in [
        (
            folio_hir::MemberNamespace::Callable,
            "\u{212a}EPT",
            "Callable \u{212a}ept",
        ),
        (
            folio_hir::MemberNamespace::Property,
            "kept",
            "Property Kept",
        ),
    ] {
        let symbol = Symbol::Member {
            namespace,
            script: "API".into(),
            name: name.into(),
        };
        assert!(
            hover_symbol(&view, &symbol)
                .unwrap()
                .declaration
                .contains(expected)
        );
    }
    let unrelated = Symbol::Member {
        namespace: folio_hir::MemberNamespace::Callable,
        script: "API".into(),
        name: "kept".into(),
    };
    assert!(external_member(&view, &unrelated).is_none());
}
