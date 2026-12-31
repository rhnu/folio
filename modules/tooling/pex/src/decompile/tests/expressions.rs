use super::*;

#[test]
fn a_snapshot_before_a_mutating_argument_stays_in_a_local() {
    let mut file = empty_script();
    let field = folio_format_pex::PexVariable {
        name: intern(&mut file, "current"),
        type_name: intern(&mut file, "Int"),
        user_flags: 0,
        default_value: Value::None,
    };
    let value = Identifier(field.name);
    file.objects[0].variables.push(field);
    let mut f = function(&mut file, "Capture", "None");
    let saved = local(&mut file, &mut f, "::temp0", "Int");
    let updated = local(&mut file, &mut f, "::temp1", "Int");
    f.instructions = vec![
        op(Op::Assign, [saved, value]),
        call(&mut file, "Change", updated, vec![]),
        call(&mut file, "Consume", Value::None, vec![saved, updated]),
    ];
    let text = single(&mut file, f);
    assert!(text.find(" = current").unwrap() < text.find("Self.Change()").unwrap());
    assert_eq!(text.matches("Self.Change()").count(), 1);
}

#[test]
fn ignoring_a_call_result_keeps_the_call_itself() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Run", "None");
    let discarded = local(&mut file, &mut f, "::temp0", "Bool");
    f.instructions = vec![call(&mut file, "Act", discarded, vec![])];
    let text = single(&mut file, f);
    assert!(text.lines().any(|line| line.trim() == "Self.Act()"));
    assert_eq!(text.matches("Self.Act()").count(), 1);
}

#[test]
fn arguments_in_reverse_production_order_are_not_reordered() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Combine", "None");
    let first = local(&mut file, &mut f, "::temp0", "Int");
    let second = local(&mut file, &mut f, "::temp1", "Int");
    f.instructions = vec![
        call(&mut file, "ReadFirst", first, vec![]),
        call(&mut file, "ReadSecond", second, vec![]),
        call(&mut file, "Write", Value::None, vec![second, first]),
    ];
    let text = single(&mut file, f);
    assert!(text.find("Self.ReadFirst()").unwrap() < text.find("Self.ReadSecond()").unwrap());
    assert_eq!(text.matches("Self.ReadFirst()").count(), 1);
    assert_eq!(text.matches("Self.ReadSecond()").count(), 1);
}

#[test]
fn repeated_reads_do_not_duplicate_an_effectful_producer() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Twice", "Int");
    let value = local(&mut file, &mut f, "::temp0", "Int");
    f.instructions = vec![
        call(&mut file, "Advance", value, vec![]),
        op(Op::IAdd, [value, value, value]),
        op(Op::Return, [value]),
    ];
    let text = single(&mut file, f);
    assert_eq!(text.matches("Self.Advance()").count(), 1);
    assert!(text.contains("Return temp0 + temp0"), "{text}");
}

#[test]
fn same_slot_writes_fold_with_arithmetic_grouping_intact() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Divide", "Int");
    let slot = local(&mut file, &mut f, "::temp0", "Int");
    f.instructions = vec![
        op(Op::ISub, [slot, Integer(4), Integer(2)]),
        op(Op::IDiv, [slot, Integer(12), slot]),
        op(Op::Return, [slot]),
    ];
    let text = single(&mut file, f);
    assert!(text.contains("Return 12 / (4 - 2)"), "{text}");
}

#[test]
fn invalid_float_bits_affect_only_the_containing_member() {
    let mut file = empty_script();
    let mut f = function(&mut file, "BadFloat", "Float");
    f.instructions = vec![op(Op::Return, [Value::Float(f32::INFINITY)])];
    file.objects[0].states[0].functions.push(f);
    let output = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!output.complete);
    assert!(output.warnings.iter().any(|s| s.contains("0x7F800000")));
}

#[test]
fn strings_and_comments_cannot_emit_an_extra_executable_line() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Message", "String");
    f.documentation_string = intern(&mut file, "}\nEndFunction");
    let value = Value::String(intern(&mut file, "quote \" \n\r\t\\"));
    f.instructions = vec![op(Op::Return, [value])];
    let text = single(&mut file, f);
    assert!(text.contains(r#"Return "quote \" \n\r\t\\""#), "{text}");
    assert_eq!(text.lines().filter(|s| *s == "EndFunction").count(), 1);
}

#[test]
fn generated_none_cast_to_reference_is_a_contextual_none_argument() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Clear", "None");
    let slot = local(&mut file, &mut f, "::temp0", "ObjectReference");
    f.instructions = vec![
        op(Op::Cast, [slot, Value::None]),
        call(&mut file, "SetMarker", Value::None, vec![slot]),
    ];
    let text = single(&mut file, f);
    assert!(text.contains("Self.SetMarker(None)"), "{text}");
}

#[test]
fn none_keeps_the_declared_array_type_for_length_search_and_indexing() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Read", "Int");
    let array = local(&mut file, &mut f, "::temp0", "Int[]");
    let result = local(&mut file, &mut f, "result", "Int");
    f.instructions = vec![
        op(Op::Assign, [array, Value::None]),
        op(Op::ArrayLength, [result, array]),
        op(Op::Assign, [array, Value::None]),
        op(
            Op::ArrayFindElement,
            [array, result, Integer(5), Integer(0)],
        ),
        op(Op::Assign, [array, Value::None]),
        op(Op::ArraySetElement, [array, Integer(1), Integer(3)]),
        op(Op::Assign, [array, Value::None]),
        op(Op::ArrayGetElement, [result, array, Integer(2)]),
        op(Op::Return, [result]),
    ];
    let text = single(&mut file, f);
    let receiver = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Int[] "))
        .unwrap();
    for suffix in [".Length", ".Find(5, 0)", "[1] = 3", "[2]"] {
        assert!(text.contains(&format!("{receiver}{suffix}")), "{text}");
    }
}

#[test]
fn none_keeps_the_declared_script_type_for_property_access_and_calls() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Update", "None");
    let receiver = local(&mut file, &mut f, "::temp0", "Other");
    let count = id(&mut file, "Count");
    let run = id(&mut file, "Run");
    f.instructions = vec![
        op(Op::Cast, [receiver, Value::None]),
        op(Op::PropSet, [count, receiver, Integer(1)]),
        op(Op::Cast, [receiver, Value::None]),
        PexInstruction::new_variadic(Op::CallMethod, vec![run, receiver, Value::None], vec![])
            .unwrap(),
    ];
    let text = single(&mut file, f);
    let receiver = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Other "))
        .unwrap();
    assert!(text.contains(&format!("{receiver}.Count = 1")), "{text}");
    assert!(text.contains(&format!("{receiver}.Run()")), "{text}");
}

#[test]
fn array_creation_and_search_keep_start_index_and_element_type() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Index", "Int");
    let items = local(&mut file, &mut f, "items", "Bool[]");
    let index = local(&mut file, &mut f, "::temp0", "Int");
    f.instructions = vec![
        op(Op::ArrayCreate, [items, Integer(2)]),
        op(Op::ArraySetElement, [items, Integer(1), Bool(true)]),
        op(
            Op::ArrayRFindElement,
            [items, index, Bool(true), Integer(-1)],
        ),
        op(Op::Return, [index]),
    ];
    let text = single(&mut file, f);
    assert!(text.contains("items = New Bool[2]"));
    assert!(text.contains("items[1] = True"));
    assert!(text.contains("Return items.RFind(True, -1)"));
}
