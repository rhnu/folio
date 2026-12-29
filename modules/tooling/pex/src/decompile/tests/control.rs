use super::*;

#[test]
fn repeated_boolean_temporary_preserves_short_circuit_calls_and_source_ranges() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Probe", "None");
    let gate = parameter(&mut file, &mut f, "enabled", "Bool");
    let condition_slot = local(&mut file, &mut f, "::temp0", "Bool");
    let sink = local(&mut file, &mut f, "::NoneVar", "None");
    f.instructions = vec![
        op(Op::Assign, [condition_slot, gate]),
        op(Op::JmpF, [condition_slot, Integer(2)]),
        call(&mut file, "Ready", condition_slot, vec![]),
        op(Op::JmpF, [condition_slot, Integer(3)]),
        call(&mut file, "Run", sink, vec![]),
        op(Op::Jmp, [Integer(1)]),
    ];
    file.objects[0].states[0].functions.push(f);
    let result = source(
        &file,
        DecompileOptions {
            annotate: true,
            ..Default::default()
        },
    );
    let condition = result
        .source
        .lines()
        .position(|line| line.contains("If enabled && Self.Ready()"))
        .unwrap();
    let pcs: Vec<_> = result
        .mappings
        .iter()
        .filter(|map| map.source_line == condition + 1)
        .flat_map(|map| map.start..map.end)
        .collect();
    assert_eq!(pcs, [0, 1, 2, 3]);
    assert!(result.source.contains("Self.Run()"));
    let mut all: Vec<_> = result
        .mappings
        .iter()
        .flat_map(|map| map.start..map.end)
        .collect();
    all.sort_unstable();
    assert_eq!(all, [0, 1, 2, 3, 4, 5]);
}

#[test]
fn dual_branches_preserve_a_negated_rhs_and_an_early_return() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Choose", "Int");
    let gate = parameter(&mut file, &mut f, "ready", "Bool");
    let condition_slot = local(&mut file, &mut f, "::temp0", "Bool");
    f.instructions = vec![
        op(Op::JmpT, [gate, Integer(3)]),
        call(&mut file, "Blocked", condition_slot, vec![]),
        op(Op::JmpT, [condition_slot, Integer(2)]),
        op(Op::Return, [Integer(1)]),
        op(Op::Return, [Integer(2)]),
    ];
    let text = single(&mut file, f);
    assert!(text.contains("If ready || !Self.Blocked()"), "{text}");
    assert!(text.find("Return 1").unwrap() < text.find("Return 2").unwrap());
}

#[test]
fn a_join_can_be_physically_before_the_second_arm() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Pick", "Int");
    let gate = parameter(&mut file, &mut f, "choice", "Bool");
    let value = local(&mut file, &mut f, "result", "Int");
    f.instructions = vec![
        op(Op::JmpF, [gate, Integer(3)]),
        op(Op::Assign, [value, Integer(1)]),
        op(Op::Return, [value]),
        op(Op::Assign, [value, Integer(2)]),
        op(Op::Jmp, [Integer(-2)]),
    ];
    let text = single(&mut file, f);
    let mut cursor = text.as_str();
    for part in [
        "If choice",
        "result = 1",
        "Else",
        "result = 2",
        "EndIf",
        "Return result",
    ] {
        cursor = cursor
            .split_once(part)
            .unwrap_or_else(|| panic!("{part} in {text}"))
            .1;
    }
}

#[test]
fn nested_if_in_while_rejoins_before_repeat() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Count", "Int");
    let count = parameter(&mut file, &mut f, "count", "Int");
    let condition_slot = local(&mut file, &mut f, "::temp0", "Bool");
    let sink = local(&mut file, &mut f, "::NoneVar", "None");
    f.instructions = vec![
        op(Op::CmpGt, [condition_slot, count, Integer(0)]),
        op(Op::JmpF, [condition_slot, Integer(6)]),
        op(Op::CmpEq, [condition_slot, count, Integer(3)]),
        op(Op::JmpF, [condition_slot, Integer(2)]),
        call(&mut file, "Three", sink, vec![]),
        op(Op::ISub, [count, count, Integer(1)]),
        op(Op::Jmp, [Integer(-6)]),
        op(Op::Return, [count]),
    ];
    let text = single(&mut file, f);
    let mut cursor = text.as_str();
    for part in [
        "While count > 0",
        "If count == 3",
        "Self.Three()",
        "EndIf",
        "count = count - 1",
        "EndWhile",
        "Return count",
    ] {
        cursor = cursor
            .split_once(part)
            .unwrap_or_else(|| panic!("{part} in {text}"))
            .1;
    }
}

#[test]
fn a_loop_prefix_is_run_before_every_test_including_the_last() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Loop", "None");
    let condition_slot = local(&mut file, &mut f, "::temp0", "Bool");
    let sink = local(&mut file, &mut f, "::NoneVar", "None");
    f.instructions = vec![
        call(&mut file, "Advance", sink, vec![]),
        call(&mut file, "Ready", condition_slot, vec![]),
        op(Op::JmpF, [condition_slot, Integer(3)]),
        call(&mut file, "Act", sink, vec![]),
        op(Op::Jmp, [Integer(-4)]),
    ];
    let text = single(&mut file, f);
    let mut cursor = text.as_str();
    for part in [
        "While ",
        "Self.Advance()",
        " = Self.Ready()",
        "If ",
        "Self.Act()",
        "EndIf",
        "EndWhile",
    ] {
        cursor = cursor
            .split_once(part)
            .unwrap_or_else(|| panic!("{part} in {text}"))
            .1;
    }
}

#[test]
fn a_jump_only_cycle_does_not_turn_into_fallthrough() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Spin", "None");
    f.instructions = vec![op(Op::Jmp, [Integer(1)]), op(Op::Jmp, [Integer(-1)])];
    let text = single(&mut file, f);
    assert!(text.contains("While True"));
    assert!(text.contains("EndWhile"));
}

#[test]
fn loop_body_can_finish_with_two_back_edges_after_jump_forwarding() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Repeat", "None");
    let gate = parameter(&mut file, &mut f, "running", "Bool");
    let branch = parameter(&mut file, &mut f, "choose", "Bool");
    f.instructions = vec![
        op(Op::JmpF, [gate, Integer(6)]),
        op(Op::JmpF, [branch, Integer(3)]),
        call(&mut file, "First", Value::None, vec![]),
        op(Op::Jmp, [Integer(2)]),
        call(&mut file, "Second", Value::None, vec![]),
        op(Op::Jmp, [Integer(-5)]),
    ];
    let text = single(&mut file, f);
    let mut cursor = text.as_str();
    for part in [
        "While running",
        "If choose",
        "Self.First()",
        "Else",
        "Self.Second()",
        "EndIf",
        "EndWhile",
    ] {
        cursor = cursor
            .split_once(part)
            .unwrap_or_else(|| panic!("{part} in {text}"))
            .1;
    }
}

#[test]
fn unreachable_executable_instructions_remain_available_as_comments() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Stop", "None");
    f.instructions = vec![
        op(Op::Return, [Value::None]),
        call(&mut file, "Unused", Value::None, vec![]),
    ];
    let text = single(&mut file, f);
    assert!(
        text.lines()
            .any(|line| line.trim_start().starts_with("; [1]") && line.contains("Unused"))
    );
    assert!(!text.contains("Self.Unused()"));
}

#[test]
fn a_cycle_with_two_entry_points_preserves_the_original_instructions() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Crossing", "None");
    let condition = parameter(&mut file, &mut f, "running", "Bool");
    f.instructions = vec![
        op(Op::JmpF, [condition, Integer(2)]),
        call(&mut file, "One", Value::None, vec![]),
        call(&mut file, "Two", Value::None, vec![]),
        op(Op::JmpT, [condition, Integer(-2)]),
        op(Op::Return, [Value::None]),
    ];
    file.objects[0].states[0].functions.push(f);
    let result = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!result.complete);
    assert_eq!(result.mappings.len(), 5);
    assert!(!result.source.contains("Function Crossing("));
}
