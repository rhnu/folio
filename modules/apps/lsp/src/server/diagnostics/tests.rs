use super::*;

#[test]
fn unlocated_project_issues_use_the_manifest_start_and_preserve_severity() {
    let issue = Diagnostic::new("target.plan", Severity::Error, "Invalid target name");
    let unlocated = item(&issue, None);
    assert_eq!(
        unlocated["range"]["start"],
        json!({"line":0, "character":0})
    );
    assert_eq!(unlocated["range"]["end"], unlocated["range"]["start"]);
    assert_eq!(unlocated["code"], "target.plan");
    assert_eq!(unlocated["severity"], 1);
    let field = Range {
        start: Position {
            line: 3,
            character: 8,
        },
        end: Position {
            line: 3,
            character: 14,
        },
    };
    let warning = Diagnostic::new("lint.level", Severity::Warning, "Check this rule");
    let located = item(&warning, Some(field));
    assert_eq!(located["range"]["start"]["line"], 3);
    assert_eq!(located["range"]["end"]["character"], 14);
    assert_eq!(located["severity"], 2);
}
