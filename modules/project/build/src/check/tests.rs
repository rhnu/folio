use std::sync::Arc;

use folio_project_model::SourceFile;
use folio_project_resolve::io::LoadedSourceInput;

use super::*;
use crate::{ProjectAnalysis, tests::support};

const TOO_LARGE: &str =
    "ScriptName Root\nFunction F()\n Int[] values = new Int[129]\nEndFunction\n";

#[test]
fn reed_conditional_reaches_only_the_script_and_backing_storage() {
    use folio_skyrim_ir::SlotId;
    let source = "@conditional script Task;
        @conditional @unmangled var active: Bool;
        @conditional export property Counter: Int;
        @editor @conditional export property Stage: Int;";
    let project = crate::tests::with_reed_sources(&[("Task", source)]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut seen = false;
    let (_, issues) = analyze(&snapshot, None, &|| false, |_, _, script| {
        if script.name != "Task" {
            return;
        }
        seen = true;
        assert_eq!(script.flags, 2);
        assert_eq!(
            script
                .variables
                .iter()
                .find(|v| v.name == "active")
                .unwrap()
                .flags,
            2
        );
        for (name, visibility) in [("Counter", 1), ("Stage", 0)] {
            let property = script.properties.iter().find(|p| p.name == name).unwrap();
            let Some(SlotId::Field(index)) = property.auto_var else {
                panic!("missing storage for {name}")
            };
            assert_eq!(property.flags, visibility);
            assert_eq!(script.variables[index].flags, 2);
        }
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert!(seen);
}

#[test]
fn membership_and_mask_updates_evaluate_operands_once_in_source_order() {
    use folio_skyrim_ir::{Op, Value};
    let source = "script Math {
        global native fn LogicalOr(a: Int, b: Int): Int;
        global native fn LogicalAnd(a: Int, b: Int): Int;
    }
    script Form {}
    script FormList : Form { native fn HasForm(item: Form?): Bool; }
    script Search : FormList {
        flags Bits: Int { Empty = 0, First = 1, Second = 2 }
        property Mask: Bits;
        native fn Read(i: Int): Int;
        native fn Item(): Form?;
        inline fn List(): FormList { Read(10); self }
        inline fn Items(): Bits[] { Read(2); new Bits[2] }
        inline fn Owner(): Search { Read(8); self }
        export fn Run() {
            let found = (Read(1) as Bits) in Items();
            let included = (Read(3) as Bits) in (Read(4) as Bits);
            Items()[Read(5)] |= Read(6) as Bits;
            Owner().Mask &= Read(9) as Bits;
            let present = Item() in List();
        }
    }";
    let mut inputs = crate::tests::reed_inputs(&[("Search", source)]);
    inputs.root.manifest.compilation.reed_skse = true;
    let project = inputs.resolve().unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut operations = Vec::new();
    let (_, issues) = analyze(&snapshot, None, &|| false, |_, _, script| {
        for function in script.functions.iter().filter(|f| f.name == "Run") {
            let blocks =
                std::iter::successors(function.blocks.first(), |block| match &block.terminator {
                    folio_skyrim_ir::Terminator::Goto(next) => function.blocks.get(next.0),
                    folio_skyrim_ir::Terminator::Return(_) => None,
                    folio_skyrim_ir::Terminator::Branch { .. } => panic!("unexpected conditional"),
                });
            for instruction in blocks
                .take(function.blocks.len())
                .flat_map(|b| &b.instructions)
            {
                let operation = match &instruction.op {
                    Op::CallMethod { name, args, .. } if name == "Read" => {
                        let [Value::Int(id)] = args.as_slice() else {
                            panic!("invalid Read argument")
                        };
                        id.to_string()
                    },
                    Op::CallMethod { name, .. } | Op::CallStatic { name, .. } => name.clone(),
                    Op::ArrayFind {
                        reverse: false,
                        start: Value::Int(0),
                        ..
                    } => "find".into(),
                    Op::ArrayGet { .. } => "index".into(),
                    Op::ArraySet { .. } => "store".into(),
                    Op::PropertyGet { .. } => "get".into(),
                    Op::PropertySet { .. } => "set".into(),
                    _ => continue,
                };
                operations.push(operation);
            }
        }
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        operations,
        [
            "1",
            "2",
            "find",
            "3",
            "4",
            "LogicalAnd",
            "2",
            "5",
            "index",
            "6",
            "LogicalOr",
            "store",
            "8",
            "get",
            "9",
            "LogicalAnd",
            "set",
            "Item",
            "10",
            "HasForm",
        ]
    );
}

#[test]
fn target_checks_reject_an_out_of_range_size_at_its_literal_even_with_an_invalid_sibling() {
    let mut loaded = support::fixture(TOO_LARGE, "Root");
    loaded
        .root
        .source_files
        .push(SourceFile::papyrus("src/Other.psc", "Other"));
    loaded.source_inputs.push(LoadedSourceInput {
        package_key: loaded.root_key.clone(),
        canonical_path: "C:/workspace/src/Other.psc".into(),
        display_path: "src/Other.psc".into(),
        script_candidate: "Other".into(),
        text: Arc::from("ScriptName Other\nFunction Test()\n Missing()\nEndFunction\n"),
    });
    let snapshot = ProjectAnalysis::new()
        .sync_project(&loaded.resolve().unwrap())
        .unwrap();
    let (_, diagnostics) = analyze(&snapshot, None, &|| false, |_, _, _| {
        panic!("invalid sources cannot emit")
    })
    .unwrap();
    let errors = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    let target = errors
        .iter()
        .find(|issue| issue.code == "target.array-size")
        .unwrap()
        .primary
        .unwrap();
    let text = snapshot.view().analysis.text(target.file).unwrap();
    assert_eq!(&text[target.range.start..target.range.end], "129");
    assert_eq!(
        errors
            .iter()
            .filter(|issue| issue.code == "target.array-size")
            .count(),
        1
    );
    assert!(
        errors
            .iter()
            .any(|issue| issue.primary.is_some_and(|span| span.file != target.file))
    );
}

#[test]
fn reed_literal_length_uses_the_target_allocation_limit() {
    for n in [128, 129] {
        let items = vec!["1"; n].join(",");
        let source = format!("script S; fn Items(): Int[] => [{items}];");
        let project = crate::tests::with_reed_sources(&[("S", &source)]);
        let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
        let issues = check_target(&snapshot, &|| false).unwrap();
        if n == 128 {
            assert!(issues.is_empty(), "{issues:?}");
        } else {
            assert!(
                issues.iter().any(|issue| issue.code == "target.array-size"),
                "{issues:?}"
            );
        }
    }
}

#[test]
fn reed_iteration_and_literal_inputs_run_once_in_written_order() {
    use folio_skyrim_ir::Op;
    let source = r#"script S;
        native fn Read(id: Int): Int;
        export fn Run() {
            let label = $"{Read(1)} / {Read(2)}";
            for (i, value) in [Read(3), Read(4)].Reversed() {
                if value == i { continue; }
                break;
            }
            for k in (Read(5)..Read(6)).Reversed() { if k == 0 { break; } }
        }"#;
    let project = crate::tests::with_reed_sources(&[("S", source)]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut calls = Vec::new();
    let (_, issues) = analyze(&snapshot, None, &|| false, |_, _, script| {
        for function in script.functions.iter().filter(|f| f.name == "Run") {
            for block in &function.blocks {
                for instruction in &block.instructions {
                    if let Op::CallMethod { name, args, .. } = &instruction.op
                        && name == "Read"
                    {
                        calls.extend_from_slice(args);
                    }
                }
            }
        }
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        calls,
        (1..=6).map(folio_skyrim_ir::Value::Int).collect::<Vec<_>>()
    );
}

#[test]
fn reed_patterns_evaluate_each_source_once_without_allocating_slices() {
    use folio_skyrim_ir::{Op, Value};
    let source = "script S;
        native fn Items(kind: Int): Int[]?;
        export fn Run(): Int {
            let [.., previous, current] = Items(1) else { return 0; };
            if let [first, last] = Items(2) {
                return first + last;
            }
            if let other = Items(3) { return other.Length; }
            previous + current
        }";
    let project = crate::tests::with_reed_sources(&[("S", source)]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut calls = Vec::new();
    let mut reads = 0;
    let (_, issues) = analyze(&snapshot, None, &|| false, |_, _, script| {
        for function in script.functions.iter().filter(|f| f.name == "Run") {
            for block in &function.blocks {
                for instruction in &block.instructions {
                    match &instruction.op {
                        Op::CallMethod { name, args, .. } if name == "Items" => {
                            calls.extend_from_slice(args);
                        },
                        Op::ArrayCreate { .. } => panic!("matching must not allocate a slice"),
                        Op::ArrayGet { .. } => reads += 1,
                        _ => {},
                    }
                }
            }
        }
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(calls, [Value::Int(1), Value::Int(2), Value::Int(3)]);
    assert_eq!(reads, 4);
}

#[test]
fn deferred_locals_and_nested_guards_are_valid_on_each_exit() {
    let source = "script S;
        native fn Record(value: Int);
        inline fn Read(values: Int[]?): Int {
            defer {
                let count = values?.Length ?? 0;
                Record(count);
            }
            let [first, ..] = values else { return 0; };
            if first < 0 { return 0; }
            first
        }
        export fn Run(items: Int[]?): Int => Read(items);";
    let project = crate::tests::with_reed_sources(&[("S", source)]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let issues = check_target(&snapshot, &|| false).unwrap();
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn one_primary_file_can_emit_two_independent_scripts_and_include_a_separate_impl() {
    let project = crate::tests::with_reed_sources(&[
        (
            "Bundle",
            "script First {} module Tools { pub fn Level(): Int => 1; } script Second {}",
        ),
        (
            "Behavior",
            "impl First; import Tools.Level; fn Value(): Int => Level();",
        ),
    ]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut emitted = Vec::new();
    let (_, issues) = analyze(&snapshot, None, &|| false, |key, file, _| {
        emitted.push((
            key.to_owned(),
            snapshot.view().sources[&file].display_path.clone(),
        ));
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(snapshot.view().analysis.script_files("first").len(), 2);
    assert_eq!(snapshot.view().analysis.script_files("second").len(), 1);
    assert_eq!(
        emitted,
        [
            ("first".to_owned(), "src/Bundle.reed".to_owned()),
            ("legacy".to_owned(), "src/Legacy.psc".to_owned()),
            ("second".to_owned(), "src/Bundle.reed".to_owned()),
        ]
    );
}

#[test]
fn error_in_impl_does_not_suppress_an_independent_owner_in_the_same_file() {
    let project = crate::tests::with_reed_sources(&[
        ("Bundle", "script First {} script Second {}"),
        (
            "Behavior",
            "impl First { fn Fail() { Absent(); } } impl Second { fn Ok() {} }",
        ),
    ]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut emitted = Vec::new();
    let (_, issues) = analyze(&snapshot, None, &|| false, |key, _, _| {
        emitted.push(key.to_owned());
    })
    .unwrap();
    assert!(issues.iter().any(|issue| issue.severity == Severity::Error
        && issue.primary.is_some_and(
            |span| snapshot.view().sources[&span.file].display_path == "src/Behavior.reed"
        )));
    assert_eq!(emitted, ["legacy", "second"], "{issues:?}");
}

#[test]
fn an_orphan_impl_does_not_hide_target_errors_in_an_adjacent_script() {
    let project = crate::tests::with_reed_sources(&[(
        "Bundle",
        "impl Missing {} script Good { fn Run() { let values = new Int[129]; } }",
    )]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let issues = check_target(&snapshot, &|| false).unwrap();
    for (code, expected) in [
        ("reed.orphan-impl", "Missing"),
        ("target.array-size", "129"),
    ] {
        assert!(
            issues.iter().any(|issue| issue.code == code
                && issue.primary.is_some_and(|span| {
                    let source = &snapshot.view().sources[&span.file];
                    &source.text[span.range.start..span.range.end] == expected
                })),
            "{issues:?}"
        );
    }
}

#[test]
fn an_invalid_inline_body_blocks_only_scripts_using_its_module() {
    let project = crate::tests::with_reed_sources(&[
        (
            "Callers",
            "script First { import Broken.Value; fn GetValue(): Int => Value(); }
                     script Second { import Good.Value; fn GetValue(): Int => Value(); }",
        ),
        (
            "Helpers",
            "module Broken { pub inline fn Value(): Int => Missing(); }
                     module Good { pub inline fn Value(): Int => 1; }",
        ),
    ]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut emitted = Vec::new();
    let (_, issues) = analyze(&snapshot, None, &|| false, |key, _, _| {
        emitted.push(key.to_owned());
    })
    .unwrap();
    assert!(issues.iter().any(|issue| issue.severity == Severity::Error
        && issue.primary.is_some_and(
            |span| snapshot.view().sources[&span.file].display_path == "src/Helpers.reed"
        )));
    assert_eq!(emitted, ["legacy", "second"], "{issues:?}");
}

#[test]
fn depth_rejection_reaches_the_shared_check_without_publishing_truncated_ir() {
    let expression = format!("1{}", " + 1".repeat(129));
    let text = format!(
        "ScriptName Root\nInt Function Sample()\n Return {expression}\nEndFunction\nFunction Next() Native\n"
    );
    let project = support::fixture(&text, "Root").resolve().unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let (_, diagnostics) = analyze(&snapshot, None, &|| false, |_, _, _| {
        panic!("truncated expression emitted")
    })
    .unwrap();
    let issue = diagnostics
        .iter()
        .find(|issue| issue.code == "papyrus.syntax")
        .unwrap();
    let at = issue.primary.unwrap().range;
    assert_eq!(&text[at.start..at.end], "+");
}

#[test]
fn unsupported_remainder_reports_the_exact_operator_in_both_forms() {
    let source = "ScriptName Root\nFunction F(Float x)\n Float y = x % 2\n x %= 2.5\nEndFunction\n";
    let project = support::fixture(source, "Root").resolve().unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let diagnostics = check_target(&snapshot, &|| false).unwrap();
    let mut locations = diagnostics
        .iter()
        .map(|issue| {
            assert_eq!(issue.code, "target.float-remainder", "{diagnostics:?}");
            let range = issue.primary.unwrap().range;
            &source[range.start..range.end]
        })
        .collect::<Vec<_>>();
    locations.sort_unstable();
    assert_eq!(locations, ["%", "%="]);
}

#[test]
fn cancelled_check_never_publishes_partial_diagnostics_and_can_retry() {
    let project = support::fixture(TOO_LARGE, "Root").resolve().unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    assert!(matches!(
        check_target(&snapshot, &|| true),
        Err(BuildError::Cancelled)
    ));
    let issues = check_target(&snapshot, &|| false).unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].code, "target.array-size");
}

#[test]
fn root_buffer_edits_do_not_relabel_an_older_target_check() {
    let allowed = TOO_LARGE.replace("129", "128");
    let disk = support::fixture(&allowed, "Root").resolve().unwrap();
    let buffers = BTreeMap::from([(
        disk.loaded().source_inputs[0].canonical_path.clone(),
        Arc::from(TOO_LARGE),
    )]);
    let changed = disk.with_overlays(buffers).unwrap();
    let mut analysis = ProjectAnalysis::new();
    let original = analysis.sync_project(&disk).unwrap();
    let edited = analysis.sync_project(&changed).unwrap();
    assert_eq!(
        check_target(&original, &|| false).unwrap(),
        [] as [Diagnostic; 0]
    );
    assert_eq!(
        check_target(&edited, &|| false).unwrap()[0].code,
        "target.array-size"
    );
}

#[test]
fn cached_target_issues_follow_edited_and_restored_sources() {
    let disk = support::fixture(TOO_LARGE, "Root").resolve().unwrap();
    let mut analysis = ProjectAnalysis::new();
    let mut cache = TargetCheckCache::default();
    let original = analysis.sync_project(&disk).unwrap();
    for _ in 0..2 {
        let issues = cache.check(&original, &|| false).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "target.array-size");
    }
    let buffers = BTreeMap::from([(
        disk.loaded().source_inputs[0].canonical_path.clone(),
        Arc::from(TOO_LARGE.replace("129", "128")),
    )]);
    let valid = analysis
        .sync_project(&disk.with_overlays(buffers).unwrap())
        .unwrap();
    assert!(matches!(
        cache.check(&valid, &|| true),
        Err(BuildError::Cancelled)
    ));
    assert_eq!(
        cache.check(&valid, &|| false).unwrap(),
        [] as [Diagnostic; 0]
    );
    let restored = analysis.sync_project(&disk).unwrap();
    assert_eq!(
        cache.check(&restored, &|| false).unwrap()[0].code,
        "target.array-size"
    );
}

#[test]
fn match_evaluates_the_subject_once_across_alternatives_and_early_exits() {
    use folio_skyrim_ir::Op;
    let source = "script S;
        native fn Choice(): Int;
        enum Decision: Int { Unknown = 0, Go = 1, Quit = -1 }
        export fn Run(first: Int, second: Int): Float {
            let kind = match Choice() {
                first | second => Decision.Go,
                Decision.Quit => Decision.Quit,
                _ => Decision.Unknown,
            };
            match kind {
                Decision.Go => 1,
                Decision.Quit => return 0.0,
                Decision.Unknown => 2.5,
            }
        }";
    let project = crate::tests::with_reed_sources(&[("S", source)]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut calls = 0;
    let (_, issues) = analyze(&snapshot, None, &|| false, |_, _, script| {
        calls += script
            .functions
            .iter()
            .filter(|f| f.name == "Run")
            .flat_map(|f| &f.blocks)
            .flat_map(|b| &b.instructions)
            .filter(|item| matches!(&item.op, Op::CallMethod { name, .. } if name == "Choice"))
            .count();
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(calls, 1);
}

#[test]
fn reed_named_values_keep_int_operands_and_resolve_forms_on_each_read() {
    use folio_skyrim_ir::{Op, Value};
    let source = r#"script Form {}
        script Spell : Form {}
        script Game { global native fn GetFormFromFile(id: Int, plugin: String): Form?; }
        script Math { global native fn LogicalOr(a: Int, b: Int): Int; }
        script Catalog {
            form Ward: Spell = "Pack.esp" @ 0xA20;
            enum Phase: Int { Start = 0, Stop = 1 }
            flags Bits: Int { First = 1, Second = 2 }
            global native fn Send(value: Int);
            export global fn Run(n: Int) {
                let active = (n as Bits) | Bits.Second;
                Send(active);
                Send(Bits.First | Bits.Second);
                Send(Phase.Stop);
                let pair = [Ward, Ward];
            }
        }"#;
    let mut inputs = crate::tests::reed_inputs(&[("Catalog", source)]);
    inputs.root.manifest.compilation.reed_skse = true;
    let project = inputs.resolve().unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let mut calls = Vec::new();
    let (_, issues) = analyze(&snapshot, None, &|| false, |_, _, script| {
        for function in script.functions.iter().filter(|f| f.name == "Run") {
            for block in &function.blocks {
                for instruction in &block.instructions {
                    if let Op::CallStatic {
                        script, name, args, ..
                    } = &instruction.op
                    {
                        calls.push((format!("{script}.{name}"), args.clone()));
                    }
                }
            }
        }
    })
    .unwrap();
    assert!(issues.is_empty(), "{issues:?}");
    let names = calls
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "Math.LogicalOr",
            "Catalog.Send",
            "Catalog.Send",
            "Catalog.Send",
            "Game.GetFormFromFile",
            "Game.GetFormFromFile"
        ]
    );
    assert_eq!(calls[0].1[1], Value::Int(2));
    assert_eq!(calls[2].1, [Value::Int(3)]);
    assert_eq!(calls[3].1, [Value::Int(1)]);
    for (_, args) in &calls[4..] {
        assert_eq!(*args, [Value::Int(0xA20), Value::String("Pack.esp".into())]);
    }
}
