//! Operands and instruction-relative label resolution shared by both assemblers.
use std::collections::HashMap;

use folio_format_pex::{PexFile, PexInstruction, PexOpcode, PexStringId, PexValue};

use super::{
    AssemblyError, Result, Syntax,
    text::{Line, Lines, Word},
};

/// Folio has explicit references for equal strings at different slots, raw text,
/// and identifiers that would otherwise look like constants.
pub(super) fn reference(file: &PexFile, word: &str, line: &Line) -> Result<PexStringId> {
    let index = word.parse().map_err(|cause| {
        line.error("expected a 16-bit string table index")
            .because(cause)
    })?;
    if usize::from(index) >= file.string_table().len() {
        return Err(line.error(format!("missing string table entry {index}")));
    }
    Ok(PexStringId::new(index))
}

pub(super) fn literal(text: &str) -> bool {
    text.eq_ignore_ascii_case("none")
        || text.eq_ignore_ascii_case("false")
        || text.eq_ignore_ascii_case("true")
        || text.starts_with(['+', '-', '.'])
        || text.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

pub(super) fn value(
    file: &mut PexFile,
    syntax: Syntax,
    line: &Line,
    word: &Word,
) -> Result<PexValue> {
    let text = word.text.as_str();
    if word.quoted {
        return Ok(PexValue::String(file.intern(text)?));
    }
    if syntax == Syntax::Folio {
        if let Some(index) = text.strip_prefix('#') {
            return Ok(PexValue::Identifier(reference(file, index, line)?));
        }
        if let Some(index) = text.strip_prefix('$') {
            return Ok(PexValue::String(reference(file, index, line)?));
        }
        if let Some(bits) = text.strip_prefix("f32:") {
            let bits = u32::from_str_radix(bits, 16)
                .map_err(|cause| line.error("invalid float bits").because(cause))?;
            return Ok(PexValue::Float(f32::from_bits(bits)));
        }
    } else {
        // The CK disassembler prints legacy Microsoft floating-point spellings
        // that its assembler does not accept. NaN payloads are absent from .pas.
        match text {
            "1.#INF00" => return Ok(PexValue::Float(f32::INFINITY)),
            "-1.#INF00" => return Ok(PexValue::Float(f32::NEG_INFINITY)),
            "1.#QNAN0" => return Ok(PexValue::Float(f32::NAN)),
            "-1.#QNAN0" | "-1.#IND00" => return Ok(PexValue::Float(-f32::NAN)),
            _ => {},
        }
    }
    if text.eq_ignore_ascii_case("none") {
        return Ok(PexValue::None);
    }
    if text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("false") {
        return Ok(PexValue::Bool(text.eq_ignore_ascii_case("true")));
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        let bits = u32::from_str_radix(hex, 16)
            .map_err(|cause| line.error("invalid hex integer").because(cause))?;
        return Ok(PexValue::Integer(bits.cast_signed()));
    }
    if literal(text) {
        if text.contains(['.', 'E', 'e']) {
            let number: f32 = text
                .parse()
                .map_err(|cause| line.error(format!("invalid float '{text}'")).because(cause))?;
            if !number.is_finite() {
                return Err(line.error(format!("float '{text}' is out of range")));
            }
            return Ok(PexValue::Float(number));
        }
        return text.parse().map(PexValue::Integer).map_err(|cause| {
            line.error(format!("invalid or out-of-range integer '{text}'"))
                .because(cause)
        });
    }
    Ok(PexValue::Identifier(file.intern(text)?))
}

struct Branch {
    line: usize,
    from: usize,
    label: String,
}

pub(super) fn instructions(
    rows: &mut Lines,
    file: &mut PexFile,
    syntax: Syntax,
) -> Result<(Vec<PexInstruction>, Vec<u16>)> {
    let mut code = Vec::new();
    let mut source = Vec::new();
    let mut labels = HashMap::new();
    let mut branches = Vec::new();
    rows.marker(".code")?;
    while !rows.at(".endCode") {
        let line = rows.next()?;
        if let Some(label) = line.command.strip_suffix(':') {
            if label.is_empty() || !line.args.is_empty() {
                return Err(line.error("a label must be on its own line"));
            }
            if label.parse::<i32>().is_ok() {
                return Err(line.error("a numeric label would be interpreted as an offset"));
            }
            if labels.insert(label.to_owned(), code.len()).is_some() {
                return Err(line.error(format!("duplicate label '{label}'")));
            }
            continue;
        }
        let op = PexOpcode::from_name(&line.command)
            .ok_or_else(|| line.error(format!("unknown instruction '{}'", line.command)))?;
        let count = op.fixed_arg_count();
        if line.args.len() < count || (!op.has_variadic_arguments() && line.args.len() != count) {
            return Err(line.error(format!(
                "{} requires {}{count} operands, got {}",
                op.ck_name(),
                if op.has_variadic_arguments() {
                    "at least "
                } else {
                    ""
                },
                line.args.len()
            )));
        }
        let mut operands = Vec::with_capacity(line.args.len());
        for (i, word) in line.args.iter().enumerate() {
            if op.is_branch() && i + 1 == count {
                if word.quoted {
                    return Err(line.error("a jump requires a label or an instruction offset"));
                }
                branches.push(Branch {
                    line: line.number,
                    from: code.len(),
                    label: word.text.to_ascii_lowercase(),
                });
                operands.push(PexValue::Integer(0));
            } else {
                operands.push(value(file, syntax, &line, word)?);
            }
        }
        let variadic = operands.split_off(count);
        code.push(PexInstruction::new_variadic(op, operands, variadic)?);
        source.push(line.source_position);
    }
    rows.marker(".endCode")?;
    for branch in branches {
        let offset = if let Ok(offset) = branch.label.parse::<i32>() {
            offset
        } else if let Some(&to) = labels.get(&branch.label) {
            to.checked_signed_diff(branch.from)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| AssemblyError::at(branch.line, "jump distance is out of range"))?
        } else {
            return Err(AssemblyError::at(
                branch.line,
                format!("undefined label '{}'", branch.label),
            ));
        };
        if let Some(arg) = code[branch.from].arguments.last_mut() {
            *arg = PexValue::Integer(offset);
        }
        if code[branch.from]
            .branch_target(branch.from)
            .is_none_or(|pc| pc > code.len())
        {
            return Err(AssemblyError::at(
                branch.line,
                "jump outside the current function",
            ));
        }
    }

    // CK fills a gap with the last known source position. A function with no
    // positions at all has an empty table, e.g. the generated state helpers.
    let mut current = source.iter().copied().flatten().next();
    let map = source
        .into_iter()
        .filter_map(|position| {
            current = position.or(current);
            current
        })
        .collect();
    Ok((code, map))
}
