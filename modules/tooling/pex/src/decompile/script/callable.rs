//! Keep the declaration and bytecode together. Only publish a PSC declaration
//! after the entire member has been recovered.
use folio_format_declarations::ParameterDefault;
use folio_format_pex::{PexFunction, PexInstruction, PexMemberKind, PexOpcode as Op, PexValue};
use folio_papyrus::{constant_literal_matches_type, normalize_constant_literal_text};
use folio_profiles::{FlagScope, TargetAbi};

use super::{
    super::{
        flow::Body,
        symbols::{Frame, Signature, is_void},
    },
    Context, MemberOutput, Output, SKYRIM, clean_comment, documentation, identifier, source_type,
};

pub(super) fn generated(context: &Context<'_>, function: &PexFunction) -> bool {
    let (Ok(name), Ok(ty)) = (
        context.text(function.name),
        context.text(function.return_type_name),
    ) else {
        return false;
    };
    let [get, goto] = TargetAbi::SkyrimSe.state_methods();
    if function.is_global
        || function.is_native
        || function.user_flags != 0
        || function
            .instructions
            .iter()
            .any(|instruction| !instruction.variadic_arguments.is_empty())
    {
        return false;
    }
    let matches = |operand: PexValue, expected: &str| matches!(operand, PexValue::Identifier(id) if context.text(id).is_ok_and(|name| name.eq_ignore_ascii_case(expected)));
    let code = function.instructions.as_slice();
    if name.eq_ignore_ascii_case(get) {
        return ty.eq_ignore_ascii_case("String")
            && function.parameters.is_empty()
            && function.locals.is_empty()
            && matches!(code, [instruction] if instruction.opcode == Op::Return
                && matches!(instruction.arguments.as_slice(), [value] if matches(*value, "::State")));
    }
    if !name.eq_ignore_ascii_case(goto) || !is_void(ty) {
        return false;
    }
    let ([parameter], [local]) = (function.parameters.as_slice(), function.locals.as_slice())
    else {
        return false;
    };
    let Ok(argument) = context.text(parameter.name) else {
        return false;
    };
    if !context
        .text(parameter.type_name)
        .is_ok_and(|ty| ty.eq_ignore_ascii_case("String"))
        || !context.text(local.type_name).is_ok_and(is_void)
        || !context
            .text(local.name)
            .is_ok_and(|name| name.eq_ignore_ascii_case("::NoneVar"))
    {
        return false;
    }
    let callback = |instruction: &PexInstruction, expected| {
        instruction.opcode == Op::CallMethod
            && matches!(instruction.arguments.as_slice(), [method, receiver, dest]
                if matches(*method, expected) && matches(*receiver, "Self") && matches(*dest, "::NoneVar"))
    };
    matches!(code, [leave, assign, enter, tail @ ..]
        if callback(leave, "OnEndState") && callback(enter, "OnBeginState")
        && assign.opcode == Op::Assign && matches!(assign.arguments.as_slice(), [dest, source]
            if matches(*dest, "::State") && matches(*source, argument))
        && (tail.is_empty() || matches!(tail, [ret] if ret.opcode == Op::Return && ret.arguments == [PexValue::None])))
}

fn label(context: &Context<'_>, kind: PexMemberKind, function: &PexFunction) -> String {
    let text = |id| context.file.resolve_string(id).unwrap_or("<unnamed>");
    match kind {
        PexMemberKind::Getter { property } => {
            format!("{}.Get", text(context.object.properties[property].name))
        },
        PexMemberKind::Setter { property } => {
            format!("{}.Set", text(context.object.properties[property].name))
        },
        PexMemberKind::State { state, .. } => {
            let state = text(context.object.states[state].name);
            let name = text(function.name);
            if state.is_empty() {
                name.to_owned()
            } else {
                format!("{state}.{name}")
            }
        },
    }
}

fn signature<'a>(
    context: &'a Context<'a>,
    kind: PexMemberKind,
    function: &PexFunction,
) -> Result<(&'a str, Signature<'a>), String> {
    match kind {
        PexMemberKind::State { state, .. } => {
            let state = context.text(context.object.states[state].name)?;
            let name = identifier(context.text(function.name)?)?;
            if TargetAbi::SkyrimSe.is_state_method(name) {
                return Err(if generated(context, function) && state.is_empty() {
                    "compiler-provided state method cannot be overridden in source".into()
                } else {
                    "nonstandard implementation of a compiler-provided state method".into()
                });
            }
            Ok((name, context.signature(state, name, function)))
        },
        PexMemberKind::Getter { property } | PexMemberKind::Setter { property } => {
            let property = &context.object.properties[property];
            context
                .file
                .check_property_contract(property)
                .map_err(|error| error.to_string())?;
            let name = if matches!(kind, PexMemberKind::Getter { .. }) {
                "Get"
            } else {
                "Set"
            };
            Ok((
                name,
                Signature {
                    event: false,
                    uncertain_kind: false,
                    declaration: None,
                    override_owner: None,
                },
            ))
        },
    }
}

fn header(
    frame: &Frame<'_>,
    kind: PexMemberKind,
    output: &mut Output,
) -> Result<(String, bool), String> {
    let context = frame.context;
    let function = frame.function;
    let (name, signature) = signature(context, kind, function)?;
    let ty = context.text(function.return_type_name)?;
    let mut line = String::new();
    if !is_void(ty) {
        line.push_str(&source_type(ty)?);
        line.push(' ');
    }
    line.push_str(if signature.event {
        "Event "
    } else {
        "Function "
    });
    line.push_str(name);
    line.push('(');
    if signature.uncertain_kind {
        output.notices.insert("PEX does not distinguish void instance functions from events. Supply matching declarations to resolve uncertain members.");
    }
    let mut restored_defaults = false;
    for (index, slot) in frame
        .slots
        .iter()
        .take(function.parameters.len())
        .enumerate()
    {
        if index > 0 {
            line.push_str(", ");
        }
        line.push_str(&slot.ty);
        line.push(' ');
        line.push_str(&slot.name);
        if !matches!(kind, PexMemberKind::State { .. }) {
            continue;
        }
        match signature
            .declaration
            .map(|member| &member.parameters()[index].default)
        {
            Some(ParameterDefault::Literal(raw)) => {
                if let Some(text) = normalize_constant_literal_text(raw)
                    && constant_literal_matches_type(&text, &slot.ty, SKYRIM)
                {
                    line.push_str(" = ");
                    line.push_str(&text);
                    restored_defaults = true;
                } else {
                    output.warning(format!("{name}: ignored invalid default for {}", slot.name));
                }
            },
            Some(ParameterDefault::Required) => {},
            None | Some(ParameterDefault::Unknown) => {
                output.notices.insert("Parameter defaults are absent from PEX. Parameters without matching declarations are shown without defaults.");
            },
        }
    }
    if restored_defaults && let Some(owner) = signature.override_owner {
        output.warning(format!(
            "{name}: parameter defaults taken from the matching {owner} override contract"
        ));
    }
    line.push(')');
    if function.is_global {
        line.push_str(" Global");
    }
    if function.is_native {
        line.push_str(" Native");
    }
    line.push_str(&context.flags(function.user_flags, FlagScope::Function, false)?);
    Ok((line, signature.event))
}

fn recover(
    context: &Context<'_>,
    kind: PexMemberKind,
    function: &PexFunction,
    indent: usize,
    output: &mut Output,
) -> Result<(), String> {
    let mut frame = Frame::new(context, function)?;
    if frame
        .inherited
        .values()
        .any(|property| property.ty.is_none())
    {
        output.notices.insert("Inherited Auto property names were recovered from Skyrim backing slots. Supply the parent declarations to confirm the property types.");
    }
    let (line, event) = header(&frame, kind, output)?;
    let body = if function.is_native {
        if !function.instructions.is_empty() {
            return Err("native declaration contains executable instructions".into());
        }
        None
    } else {
        Some(Body::recover(&mut frame)?)
    };
    for (raw, name) in &frame.original_names {
        output.line(
            indent,
            &format!("; PEX slot {} is named {name} here", clean_comment(raw)),
        );
    }
    output.line(indent, &line);
    documentation(context, function.documentation_string, output, indent);
    if let Some(body) = body {
        let mut out = MemberOutput {
            file: context.file,
            function,
            member: &label(context, kind, function),
            output,
        };
        body.write(&mut out, indent + 1);
        output.line(indent, if event { "EndEvent" } else { "EndFunction" });
    }
    Ok(())
}

pub(in super::super) fn member(
    context: &Context<'_>,
    kind: PexMemberKind,
    function: &PexFunction,
    indent: usize,
    output: &mut Output,
) {
    if let Err(error) = recover(context, kind, function, indent, output) {
        unrecovered(context, kind, function, indent, output, &error);
    }
}

pub(super) fn unrecovered(
    context: &Context<'_>,
    kind: PexMemberKind,
    function: &PexFunction,
    indent: usize,
    output: &mut Output,
    reason: &str,
) {
    let member = label(context, kind, function);
    output.incomplete(indent, format!("{member}: {reason}"));
    let text = |id| clean_comment(context.file.resolve_string(id).unwrap_or("<unnamed>"));
    let parameters = function
        .parameters
        .iter()
        .map(|param| format!("{} {}", text(param.type_name), text(param.name)))
        .collect::<Vec<_>>()
        .join(", ");
    output.line(
        indent,
        &format!(
            "; {} {}({parameters})",
            text(function.return_type_name),
            clean_comment(&member)
        ),
    );
    for local in &function.locals {
        output.line(
            indent + 1,
            &format!("; Local {} {}", text(local.type_name), text(local.name)),
        );
    }
    MemberOutput {
        file: context.file,
        function,
        member: &member,
        output,
    }
    .assembly(indent + 1, 0..function.instructions.len());
}
