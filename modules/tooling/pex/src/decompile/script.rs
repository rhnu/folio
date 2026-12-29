//! Render one complete object, preserving the relationship between property
//! names and their storage even when a compiler used nonstandard slot names.
use std::collections::HashSet;

use folio_format_declarations::{MemberData, PropertyAccess};
use folio_format_pex::{PexMemberKind, PexOpcode, PexProperty, PexStringId, PexValue};
use folio_papyrus::constant_literal_matches_type;
use folio_profiles::FlagScope;

use super::{
    MemberOutput, Output, SKYRIM, clean_comment,
    symbols::{Context, Field, identifier, literal, source_type},
};

mod callable;

pub(super) use callable::member;

pub(super) fn script(context: &Context<'_>, output: &mut Output) {
    let object = context.object;
    match header(context) {
        Ok(text) => output.line(0, &text),
        Err(error) => output.incomplete(0, format!("script {:?}: {error}", context.name)),
    }
    documentation(context, object.documentation_string, output, 0);
    let mut variables = false;
    for variable in &object.variables {
        let field = match context
            .text(variable.name)
            .and_then(|name| context.field(name))
        {
            Ok(Some(field)) => field,
            Ok(None) => {
                output.incomplete(
                    0,
                    format!("unresolved variable at string #{}", variable.name.index()),
                );
                continue;
            },
            Err(error) => {
                output.incomplete(0, error);
                continue;
            },
        };
        if field.auto {
            continue;
        }
        if !variables {
            output.separate();
            variables = true;
        }
        match variable_declaration(context, field) {
            Ok(text) => output.line(0, &text),
            Err(error) => output.incomplete(0, format!("variable {:?}: {error}", field.name)),
        }
    }

    let mut properties = HashSet::new();
    for (index, property) in object.properties.iter().enumerate() {
        if let Some(name) = context.file.resolve_string(property.name)
            && !properties.insert(name.to_ascii_lowercase())
        {
            output.incomplete(0, format!("duplicate property {name:?}"));
        }
        emit_property(context, index, property, output);
    }
    states(context, output);
}

fn header(context: &Context<'_>) -> Result<String, String> {
    let mut line = format!("ScriptName {}", identifier(context.name)?);
    if !context.parent.is_empty() {
        line.push_str(" Extends ");
        line.push_str(identifier(context.parent)?);
    }
    if context
        .declaration
        .is_some_and(|index| index.script.is_native)
    {
        line.push_str(" Native");
    }
    line.push_str(&context.flags(context.object.user_flags, FlagScope::Script, false)?);
    Ok(line)
}

fn documentation(context: &Context<'_>, id: PexStringId, output: &mut Output, indent: usize) {
    let Ok(doc) = context.text(id) else {
        output.warning(format!("unknown documentation string #{}", id.index()));
        return;
    };
    if doc.is_empty() {
        return;
    }
    // A closing brace would end the documentation block early. Keep such
    // content in line comments and never interpolate it into executable code.
    if doc.contains(['}', '\0']) {
        for line in doc.lines() {
            output.line(indent, &format!("; {}", clean_comment(line)));
        }
    } else {
        output.line(indent, &format!("{{{doc}}}"));
    }
}

fn initializer(context: &Context<'_>, field: &Field<'_>, required: bool) -> Result<String, String> {
    let value = field.variable.default_value;
    if !required && value == PexValue::None {
        return Ok(String::new());
    }
    let text = literal(context.file, value)?;
    if !constant_literal_matches_type(&text, field.ty, SKYRIM) {
        return Err(format!(
            "initializer {text} is incompatible with {}",
            field.ty
        ));
    }
    Ok(format!(" = {text}"))
}

fn variable_declaration(context: &Context<'_>, field: &Field<'_>) -> Result<String, String> {
    let ty = source_type(field.ty)?;
    let name = identifier(field.name)?;
    let initial = initializer(context, field, false)?;
    let flags = context.flags(field.variable.user_flags, FlagScope::Variable, false)?;
    Ok(format!("{ty} {name}{initial}{flags}"))
}

/// The CK and Folio lower `AutoReadOnly` to a literal-returning getter. A
/// declared manual getter with the same code should retain its original form.
fn constant_getter(
    context: &Context<'_>,
    property: &PexProperty,
    name: &str,
    ty: &str,
) -> Option<String> {
    let getter = property.read_function.as_ref()?;
    let [instruction] = getter.instructions.as_slice() else {
        return None;
    };
    let [value] = instruction.arguments.as_slice() else {
        return None;
    };
    if property.is_writable
        || getter.is_native
        || getter.is_global
        || getter.user_flags != 0
        || !getter.locals.is_empty()
        || !context.text(getter.documentation_string).ok()?.is_empty()
        || instruction.opcode != PexOpcode::Return
        || !instruction.variadic_arguments.is_empty()
        || context
            .declaration
            .and_then(|index| index.properties.get(&name.to_ascii_lowercase()))
            .is_some_and(|member| {
                matches!(&member.data,
                MemberData::Property { ty: declared, access: PropertyAccess::Manual { .. }, .. }
                if declared.eq_ignore_ascii_case(ty))
            })
    {
        return None;
    }
    let literal = literal(context.file, *value).ok()?;
    constant_literal_matches_type(&literal, ty, SKYRIM).then_some(literal)
}

enum PropertyForm {
    Auto,
    ConstantGetter,
    Manual,
}

fn property_declaration(
    context: &Context<'_>,
    property: &PexProperty,
) -> Result<(String, PropertyForm), String> {
    context
        .file
        .check_property_contract(property)
        .map_err(|err| err.to_string())?;
    let name = identifier(context.text(property.name)?)?;
    let ty = source_type(context.text(property.type_name)?)?;
    let mut line = format!("{ty} Property {name}");
    let mut flags = property.user_flags;
    let form = if property.is_auto {
        let slot = context.text(property.auto_var.ok_or("no backing slot")?)?;
        let field = context
            .field(slot)?
            .ok_or_else(|| format!("missing backing slot {slot:?}"))?;
        if !field.ty.eq_ignore_ascii_case(&ty) {
            return Err(format!(
                "backing slot {slot:?} has type {} instead of {ty}",
                field.ty
            ));
        }
        flags |= field.variable.user_flags;
        line.push_str(&initializer(context, field, !property.is_writable)?);
        line.push_str(if property.is_writable {
            " Auto"
        } else {
            " AutoReadOnly"
        });
        PropertyForm::Auto
    } else if let Some(value) = constant_getter(context, property, name, &ty) {
        line.push_str(" = ");
        line.push_str(&value);
        line.push_str(" AutoReadOnly");
        PropertyForm::ConstantGetter
    } else {
        PropertyForm::Manual
    };
    line.push_str(&context.flags(
        flags,
        FlagScope::Property,
        property.is_auto && property.is_writable,
    )?);
    Ok((line, form))
}

fn emit_property(context: &Context<'_>, index: usize, property: &PexProperty, output: &mut Output) {
    let name = context
        .file
        .resolve_string(property.name)
        .unwrap_or("<unnamed>");
    let form = match property_declaration(context, property) {
        Ok((line, form)) => {
            if matches!(form, PropertyForm::Manual)
                || output.result.source.ends_with("EndProperty\n")
            {
                output.separate();
            }
            if let (PropertyForm::ConstantGetter, Some(getter)) = (&form, &property.read_function) {
                MemberOutput {
                    file: context.file,
                    function: getter,
                    member: &format!("{name}.Get"),
                    output,
                }
                .emit(0, &line, &[0]);
            } else {
                output.line(0, &line);
            }
            documentation(context, property.documentation_string, output, 0);
            Some(form)
        },
        Err(error) => {
            output.incomplete(0, format!("property {name:?}: {error}"));
            None
        },
    };
    if matches!(
        form,
        Some(PropertyForm::Auto | PropertyForm::ConstantGetter)
    ) {
        return;
    }
    for (kind, function) in [
        (
            PexMemberKind::Getter { property: index },
            property.read_function.as_ref(),
        ),
        (
            PexMemberKind::Setter { property: index },
            property.write_function.as_ref(),
        ),
    ] {
        if let Some(function) = function {
            if form.is_none() {
                callable::unrecovered(
                    context,
                    kind,
                    function,
                    1,
                    output,
                    "invalid property declaration",
                );
            } else {
                member(context, kind, function, 1, output);
            }
        }
    }
    if form.is_some() {
        output.line(0, "EndProperty");
    }
}

fn states(context: &Context<'_>, output: &mut Output) {
    let auto = match context.text(context.object.auto_state_name) {
        Ok(name) => name,
        Err(error) => {
            output.incomplete(0, format!("auto state: {error}"));
            ""
        },
    };
    let mut names = HashSet::new();
    for (index, state) in context.object.states.iter().enumerate() {
        let name = context
            .file
            .resolve_string(state.name)
            .unwrap_or("<unnamed>");
        if !names.insert(name.to_ascii_lowercase()) {
            output.incomplete(0, format!("duplicate state {name:?}"));
        }
        let explicit_state = !name.is_empty();
        if explicit_state {
            output.separate();
            match identifier(name) {
                Ok(_) if name.eq_ignore_ascii_case(auto) => {
                    output.line(0, &format!("Auto State {name}"));
                },
                Ok(_) => output.line(0, &format!("State {name}")),
                Err(error) => output.incomplete(0, format!("state {name:?}: {error}")),
            }
        }
        let indent = usize::from(explicit_state);
        let mut functions = HashSet::new();
        let mut separate = !explicit_state;
        for (ordinal, function) in state.functions.iter().enumerate() {
            let kind = PexMemberKind::State {
                state: index,
                function: ordinal,
            };
            if let Some(method) = context.file.resolve_string(function.name)
                && !functions.insert(method.to_ascii_lowercase())
            {
                output.incomplete(
                    indent,
                    format!("duplicate callable {method:?} in state {name:?}"),
                );
            }
            if !explicit_state && callable::generated(context, function) {
                if output.annotate {
                    let label = context
                        .file
                        .resolve_string(function.name)
                        .unwrap_or_default();
                    output.separate();
                    output.line(0, &format!("; Compiler-provided {label}"));
                    MemberOutput {
                        file: context.file,
                        function,
                        member: label,
                        output,
                    }
                    .assembly(0, 0..function.instructions.len());
                }
                continue;
            }
            if separate {
                output.separate();
            }
            member(context, kind, function, indent, output);
            separate = true;
        }
        if explicit_state {
            output.line(0, "EndState");
        }
    }
    if !auto.is_empty() && !names.contains(&auto.to_ascii_lowercase()) {
        output.incomplete(0, format!("auto state {auto:?} has no state table entry"));
    }
}
