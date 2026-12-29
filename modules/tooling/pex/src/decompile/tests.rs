//! Small in-memory bytecode examples. No source compiler, files or SDK are required.
use folio_format_pex::{
    PexInstruction, PexLocal, PexMemberKind, PexObject, PexOpcode as Op, PexParameter, PexProperty,
    PexState, PexStringId,
    PexValue::{self as Value, Bool, Identifier, Integer},
};

use super::*;

mod control;
mod declarations;
mod expressions;

fn intern(file: &mut PexFile, text: &str) -> PexStringId {
    file.intern(text).expect("short table entry")
}

fn id(file: &mut PexFile, name: &str) -> Value { Identifier(intern(file, name)) }

fn empty_script() -> PexFile {
    let mut file = PexFile::default();
    let empty = intern(&mut file, "");
    let name = intern(&mut file, "Demo");
    file.objects.push(PexObject {
        name,
        parent_class_name: empty,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: empty,
        variables: Vec::new(),
        properties: Vec::new(),
        states: vec![PexState {
            name: empty,
            functions: Vec::new(),
        }],
    });
    file
}

fn function(file: &mut PexFile, name: &str, ty: &str) -> PexFunction {
    PexFunction {
        name: intern(file, name),
        return_type_name: intern(file, ty),
        documentation_string: intern(file, ""),
        user_flags: 0,
        is_global: false,
        is_native: false,
        parameters: Vec::new(),
        locals: Vec::new(),
        instructions: Vec::new(),
    }
}

fn local(file: &mut PexFile, f: &mut PexFunction, name: &str, ty: &str) -> Value {
    let name = intern(file, name);
    f.locals.push(PexLocal {
        name,
        type_name: intern(file, ty),
    });
    Identifier(name)
}

fn parameter(file: &mut PexFile, f: &mut PexFunction, name: &str, ty: &str) -> Value {
    let name = intern(file, name);
    f.parameters.push(PexParameter {
        name,
        type_name: intern(file, ty),
    });
    Identifier(name)
}

fn op<const N: usize>(opcode: Op, args: [Value; N]) -> PexInstruction {
    PexInstruction::new(opcode, args.into()).expect("correct arity")
}

fn call(file: &mut PexFile, method: &str, dest: Value, args: Vec<Value>) -> PexInstruction {
    let receiver = id(file, "self");
    PexInstruction::new_variadic(Op::CallMethod, vec![id(file, method), receiver, dest], args)
        .expect("method call")
}

fn source(file: &PexFile, options: DecompileOptions<'_>) -> Decompiled {
    let output = decompile(file, &options).expect("selected script exists");
    assert!(output.complete, "{:?}\n{}", output.warnings, output.source);
    if options.member.is_none() {
        let parsed = folio_papyrus::parse(&output.source, SKYRIM);
        assert!(
            parsed.errors.is_empty(),
            "{:?}\n{}",
            parsed.errors,
            output.source
        );
    }
    output
}

fn single(file: &mut PexFile, f: PexFunction) -> String {
    file.objects[0].states[0].functions.push(f);
    source(file, DecompileOptions::default()).source
}

#[test]
fn unrecovered_members_are_comments_and_do_not_hide_recoverable_ones() {
    let mut file = empty_script();
    let mut bad = function(&mut file, "Broken", "None");
    bad.instructions.push(op(Op::Jmp, [Integer(-1)]));
    let mut good = function(&mut file, "Answer", "Int");
    good.instructions.push(op(Op::Return, [Integer(42)]));
    file.objects[0].states[0].functions.extend([bad, good]);
    let output = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!output.complete);
    assert!(output.source.contains("; [0]"));
    assert!(
        output
            .warnings
            .iter()
            .any(|s| s.contains("Broken") && s.contains("branch"))
    );
    let executable: Vec<_> = output
        .source
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with(';'))
        .collect();
    assert!(executable.iter().all(|line| !line.contains("Broken")));
    assert!(executable.contains(&"Return 42"));
    for mapping in output.mappings {
        let text = output
            .source
            .lines()
            .nth(mapping.source_line - 1)
            .unwrap()
            .trim();
        if mapping.member == "Broken" {
            assert!(text.starts_with("; [0]"));
        } else {
            assert_eq!(text, "Return 42");
        }
    }
}

#[test]
fn a_typed_function_preserves_ck_fallthrough_without_inventing_values() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Incomplete", "Float");
    f.instructions.push(op(Op::Nop, []));
    file.objects[0].states[0].functions.push(f);
    let result = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(result.complete);
    assert!(!result.source.contains("Return"));
    assert!(result.warnings.iter().any(|s| s.contains("fallthrough")));
}

#[test]
fn invalid_selection_is_distinct_from_an_unrecoverable_body() {
    let file = empty_script();
    let member = PexMemberId {
        object: 0,
        kind: PexMemberKind::Getter { property: 0 },
    };
    let options = DecompileOptions {
        member: Some(member),
        ..Default::default()
    };
    assert!(decompile(&file, &options).is_err());
}
