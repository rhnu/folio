//! Render CK declarations and code in binary order. The lossless syntax uses
//! explicit #identifier and $string indices only where plain text is ambiguous.
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write,
};

use encoding_rs::WINDOWS_1252;
use folio_format_pex::{
    PexDebugFunctionType, PexFile, PexFunction, PexMemberId, PexMemberKind, PexObject, PexOpcode,
    PexStringId, PexTextField, PexValue, SKYRIM_WRITE_VERSION,
};

use super::{AssemblyError, Listing, Result, Syntax, code, text::quote};

pub(super) fn render(file: &PexFile, syntax: Syntax) -> Result<Listing> {
    if !file.is_complete() {
        return Err(AssemblyError::new(
            "incomplete PEX cannot be disassembled for reassembly",
        ));
    }
    let mut names = HashSet::new();
    let duplicates = file
        .string_table()
        .iter()
        .filter_map(|s| (!names.insert(s.as_str())).then_some(s.as_str()))
        .collect::<HashSet<_>>();
    let slots = debug_slots(file);
    let mut writer = Writer {
        file,
        syntax,
        slots,
        text: String::new(),
        atoms: Atoms {
            file,
            syntax,
            duplicates,
            first_spelling: HashMap::new(),
            literals: HashSet::new(),
            byte_spelling: false,
        },
    };
    writer.script()?;
    if syntax == Syntax::Folio {
        return Ok(Listing {
            text: writer.text,
            warnings: Vec::new(),
            encoded: None,
        });
    }
    let mut warnings = ck_warnings(&writer);
    let text = std::mem::take(&mut writer.text);
    let encoded = if file.layout.has_legacy_text() {
        // Preserve literal bytes even when a single file combines UTF-8 and older
        // encodings. The terminal view above remains valid Unicode.
        writer.atoms.byte_spelling = true;
        writer.script()?;
        let (bytes, _, errors) = WINDOWS_1252.encode(&writer.text);
        if errors {
            return Err(AssemblyError::new(
                "cannot preserve CK text encoding, use .fpas",
            ));
        }
        warnings.push(
            "Use the saved .pas for CK assembly. The terminal displays legacy text as Unicode."
                .into(),
        );
        Some(bytes.into_owned())
    } else {
        None
    };
    Ok(Listing {
        text,
        warnings,
        encoded,
    })
}

fn ck_warnings(writer: &Writer<'_>) -> Vec<String> {
    let file = writer.file;
    let mut warnings = Vec::new();
    if !file.layout.is_empty() {
        warnings.push("CK assembly rebuilds the binary layout and does not preserve original size conventions, flag bytes or trailing data".into());
    }
    if !writer.atoms.duplicates.is_empty() {
        warnings.push("duplicate string table entries will be merged by CK".into());
    }
    if file.header().pex_version() != SKYRIM_WRITE_VERSION {
        warnings.push("Skyrim SE PapyrusAssembler emits PEX 3.2".into());
    }
    if let Some(debug) = &file.debug_info {
        let unmapped = debug
            .functions
            .iter()
            .filter(|f| !f.instruction_line_map.is_empty())
            .count()
            - writer.slots.len();
        if unmapped != 0 {
            warnings.push(format!("{unmapped} ambiguous or inconsistent debug mappings cannot be emitted in CK assembly"));
        }
        for (i, record) in debug.functions.iter().enumerate() {
            if let PexDebugFunctionType::Unknown(tag) = record.function_type {
                warnings.push(format!(
                    "debug entry {i} has unknown kind {tag}, omitted by CK"
                ));
            }
        }
    } else {
        warnings.push("CK may add debug records to this stripped script".into());
    }
    if file
        .member_ids()
        .filter_map(|id| file.function(id))
        .any(|f| {
            f.instructions
                .iter()
                .any(|ins| ins.opcode == PexOpcode::Nop)
        })
    {
        warnings.push("PapyrusAssembler removes Noop instructions".into());
    }
    // CK inserts the command-line object spelling before reading the .pas.
    // A script name also used as a literal therefore has a case-sensitive effect.
    for object in &file.objects {
        if let Some(name) = file.resolve_string(object.name)
            && writer.atoms.literals.contains(name)
        {
            warnings.push(format!(
                "Pass '{name}' to PapyrusAssembler with exactly this capitalization. CK also uses it for a string literal."
            ));
        }
    }
    warnings
}

use crate::lines::debug_slots;

struct Atoms<'a> {
    file: &'a PexFile,
    syntax: Syntax,
    duplicates: HashSet<&'a str>,
    first_spelling: HashMap<String, &'a str>,
    literals: HashSet<&'a str>,
    byte_spelling: bool,
}

impl Atoms<'_> {
    /// In the byte-preserving pass carry all source bytes through a single
    /// reversible code page. Only ASCII punctuation is escaped by CK.
    fn spelling<'a>(&self, field: PexTextField, text: &'a str) -> Cow<'a, str> {
        if !self.byte_spelling
            || text.is_ascii()
            || self
                .file
                .layout
                .original_text(field)
                .is_some_and(|raw| WINDOWS_1252.decode_without_bom_handling(raw).0 == text)
        {
            return Cow::Borrowed(text);
        }
        WINDOWS_1252.decode_without_bom_handling(text.as_bytes()).0
    }

    fn reference(&mut self, id: PexStringId, quoted: bool, operand: bool) -> Result<String> {
        let Some(text) = self.file.resolve_string(id) else {
            return Err(AssemblyError::new(format!(
                "missing string table entry {}",
                id.index()
            )));
        };
        let legacy = self
            .file
            .layout
            .original_text(PexTextField::String(id))
            .is_some();
        let ambiguous = !quoted
            && (text.contains([';', '"', '\0'])
                || text.chars().any(char::is_whitespace)
                || text.starts_with(['$', '#'])
                || text.starts_with("f32:")
                || text.is_empty()
                || (operand && code::literal(text)));
        if self.syntax == Syntax::Folio && (self.duplicates.contains(text) || ambiguous || legacy) {
            let prefix = if operand && quoted { '$' } else { '#' };
            return Ok(format!("{prefix}{}", id.index()));
        }
        if self.syntax == Syntax::Ck {
            if ambiguous {
                return Err(AssemblyError::new(format!(
                    "CK assembly cannot preserve string table entry {} as an operand or name, use .fpas",
                    id.index()
                )));
            }
            // CK interns identifiers and literals together, using the first
            // spelling even when case changes the value of a string literal.
            let first = self
                .first_spelling
                .entry(text.to_ascii_lowercase())
                .or_insert(text);
            if quoted && operand && text != *first {
                return Err(AssemblyError::new(format!(
                    "CK would merge string literal #{} with a differently cased spelling, use .fpas",
                    id.index()
                )));
            }
            if quoted && operand {
                self.literals.insert(text);
            }
        }
        let text = self.spelling(PexTextField::String(id), text);
        if quoted {
            quote(&text, self.syntax)
        } else {
            Ok(text.into_owned())
        }
    }

    fn name(&mut self, id: PexStringId) -> Result<String> { self.reference(id, false, false) }

    fn optional_name(&mut self, id: PexStringId) -> Result<String> {
        if self.file.resolve_string(id) == Some("")
            && (self.syntax == Syntax::Ck || !self.duplicates.contains(""))
        {
            return Ok(String::new());
        }
        self.name(id)
    }

    fn value(&mut self, value: PexValue) -> Result<String> {
        match value {
            PexValue::None => Ok("None".into()),
            PexValue::Bool(value) => Ok(if value { "True" } else { "False" }.into()),
            PexValue::Integer(value) => Ok(value.to_string()),
            PexValue::Float(value) if !value.is_finite() => {
                if self.syntax == Syntax::Ck {
                    return Err(AssemblyError::new(
                        "CK cannot preserve a non-finite float, use .fpas",
                    ));
                }
                Ok(format!("f32:{:08x}", value.to_bits()))
            },
            PexValue::Float(value) => {
                let mut text = value.to_string();
                if !text.contains('.') {
                    text.push_str(".0");
                }
                Ok(text)
            },
            PexValue::Identifier(id) => self.reference(id, false, true),
            PexValue::String(id) => self.reference(id, true, true),
        }
    }
}

struct Writer<'a> {
    file: &'a PexFile,
    syntax: Syntax,
    slots: HashMap<PexMemberId, usize>,
    text: String,
    atoms: Atoms<'a>,
}

impl Writer<'_> {
    fn line(&mut self, depth: usize, text: &str) {
        self.text.extend(std::iter::repeat_n('\t', depth));
        self.text.push_str(text.trim_end_matches([' ', '\t']));
        self.text.push('\n');
    }

    fn script(&mut self) -> Result<()> {
        let header = self.file.header();
        if self.syntax == Syntax::Folio {
            self.line(0, ".fpas 1");
            let version = header.pex_version();
            self.line(
                0,
                &format!(".version {} {}", version.major(), version.minor()),
            );
        }
        self.line(0, ".info");
        self.line(
            1,
            &format!(
                ".source {}",
                quote(
                    &self
                        .atoms
                        .spelling(PexTextField::Source, header.source_file_name()),
                    self.syntax
                )?
            ),
        );
        let modified = self
            .file
            .debug_info
            .as_ref()
            .map_or(0, |d| d.modification_time);
        self.line(1, &format!(".modifyTime {modified}"));
        self.line(1, &format!(".compileTime {}", header.compilation_time()));
        self.line(
            1,
            &format!(
                ".user {}",
                quote(
                    &self.atoms.spelling(PexTextField::User, header.user_name()),
                    self.syntax
                )?
            ),
        );
        self.line(
            1,
            &format!(
                ".computer {}",
                quote(
                    &self
                        .atoms
                        .spelling(PexTextField::Computer, header.computer_name()),
                    self.syntax
                )?
            ),
        );
        self.line(0, ".endInfo");
        if self.syntax == Syntax::Folio {
            self.preamble()?;
        }
        self.line(0, ".userFlagsRef");
        for flag in &self.file.user_flags {
            let name = self.atoms.name(flag.name)?;
            if self.syntax == Syntax::Ck && u32::from(flag.bit_index) >= u32::BITS {
                return Err(AssemblyError::new(format!(
                    "PapyrusAssembler rejects user flag '{name}' at bit {}, use .fpas",
                    flag.bit_index
                )));
            }
            self.line(1, &format!(".flag {name} {}", flag.bit_index));
        }
        self.line(0, ".endUserFlagsRef");
        self.line(0, ".objectTable");
        for (index, object) in self.file.objects.iter().enumerate() {
            self.object(index, object)?;
        }
        self.line(0, ".endObjectTable");
        Ok(())
    }

    fn preamble(&mut self) -> Result<()> {
        let layout = serde_json::to_string(&self.file.layout)
            .map_err(|cause| AssemblyError::new("cannot serialize PEX layout").because(cause))?;
        self.line(0, &format!(".layout {layout}"));
        self.line(0, ".stringTable");
        for (i, text) in self.file.string_table().iter().enumerate() {
            self.line(1, &format!(".string {i} {}", quote(text, self.syntax)?));
        }
        self.line(0, ".endStringTable");
        if let Some(debug) = &self.file.debug_info {
            let inline = self.slots.values().copied().collect::<HashSet<_>>();
            self.line(0, ".debugInfo");
            for (i, record) in debug.functions.iter().enumerate() {
                let mut line = format!(
                    ".debug {} {} {} {}",
                    record.object_name.index(),
                    record.state_name.index(),
                    record.function_name.index(),
                    record.function_type.as_byte()
                );
                if inline.contains(&i) {
                    line.push_str(" inline");
                } else {
                    for n in &record.instruction_line_map {
                        line.push(' ');
                        line.push_str(&n.to_string());
                    }
                }
                self.line(1, &line);
            }
            self.line(0, ".endDebugInfo");
        }
        Ok(())
    }

    fn metadata(&mut self, depth: usize, flags: u32, doc: PexStringId) -> Result<()> {
        self.line(depth, &format!(".userFlags {flags}"));
        let text = self.atoms.reference(doc, true, false)?;
        self.line(depth, &format!(".docString {text}"));
        Ok(())
    }

    fn object(&mut self, object: usize, obj: &PexObject) -> Result<()> {
        let name = self.atoms.name(obj.name)?;
        let parent = self.atoms.optional_name(obj.parent_class_name)?;
        self.line(1, &format!(".object {name} {parent}"));
        self.metadata(2, obj.user_flags, obj.documentation_string)?;
        let state = self.atoms.optional_name(obj.auto_state_name)?;
        self.line(2, &format!(".autoState {state}"));
        self.line(2, ".variableTable");
        for variable in &obj.variables {
            let name = self.atoms.name(variable.name)?;
            let ty = self.atoms.name(variable.type_name)?;
            self.line(3, &format!(".variable {name} {ty}"));
            self.line(4, &format!(".userFlags {}", variable.user_flags));
            let initial = self.atoms.value(variable.default_value)?;
            self.line(4, &format!(".initialValue {initial}"));
            self.line(3, ".endVariable");
        }
        self.line(2, ".endVariableTable");
        self.line(2, ".propertyTable");
        for (property, prop) in obj.properties.iter().enumerate() {
            let name = self.atoms.name(prop.name)?;
            let ty = self.atoms.name(prop.type_name)?;
            let auto = if prop.is_auto { " auto" } else { "" };
            self.line(3, &format!(".property {name} {ty}{auto}"));
            self.metadata(4, prop.user_flags, prop.documentation_string)?;
            if let Some(backing) = prop.auto_var {
                let variable = self.atoms.name(backing)?;
                self.line(4, &format!(".autoVar {variable}"));
                if !prop.is_readable || !prop.is_writable {
                    if self.syntax == Syntax::Ck {
                        return Err(AssemblyError::new(format!(
                            "CK would change the access flags of automatic property '{name}'"
                        )));
                    }
                    let mask = u8::from(prop.is_readable) | (u8::from(prop.is_writable) << 1);
                    self.line(4, &format!(".access {mask}"));
                }
            }
            if let Some(getter) = &prop.read_function {
                self.function(
                    PexMemberId {
                        object,
                        kind: PexMemberKind::Getter { property },
                    },
                    getter,
                )?;
            }
            if let Some(setter) = &prop.write_function {
                self.function(
                    PexMemberId {
                        object,
                        kind: PexMemberKind::Setter { property },
                    },
                    setter,
                )?;
            }
            self.line(3, ".endProperty");
        }
        self.line(2, ".endPropertyTable");
        self.line(2, ".stateTable");
        for (state, entry) in obj.states.iter().enumerate() {
            let name = self.atoms.optional_name(entry.name)?;
            self.line(3, &format!(".state {name}"));
            for (function, body) in entry.functions.iter().enumerate() {
                self.function(
                    PexMemberId {
                        object,
                        kind: PexMemberKind::State { state, function },
                    },
                    body,
                )?;
            }
            self.line(3, ".endState");
        }
        self.line(2, ".endStateTable");
        self.line(1, ".endObject");
        Ok(())
    }

    fn function(&mut self, id: PexMemberId, body: &PexFunction) -> Result<()> {
        let name = match id.kind {
            PexMemberKind::Getter { .. } => "get".to_owned(),
            PexMemberKind::Setter { .. } => "set".to_owned(),
            PexMemberKind::State { .. } => self.atoms.name(body.name)?,
        };
        let native = if body.is_native { " native" } else { "" };
        let global = if body.is_global { " static" } else { "" };
        self.line(4, &format!(".function {name}{native}{global}"));
        self.metadata(5, body.user_flags, body.documentation_string)?;
        let ret = self.atoms.name(body.return_type_name)?;
        self.line(5, &format!(".return {ret}"));
        self.line(5, ".paramTable");
        for param in &body.parameters {
            let name = self.atoms.name(param.name)?;
            let ty = self.atoms.name(param.type_name)?;
            self.line(6, &format!(".param {name} {ty}"));
        }
        self.line(5, ".endParamTable");
        if !body.is_native || !body.locals.is_empty() || !body.instructions.is_empty() {
            if body.is_native && self.syntax == Syntax::Ck {
                return Err(AssemblyError::new(format!(
                    "native function '{name}' contains data CK assembly cannot express"
                )));
            }
            self.line(5, ".localTable");
            for local in &body.locals {
                let name = self.atoms.name(local.name)?;
                let ty = self.atoms.name(local.type_name)?;
                self.line(6, &format!(".local {name} {ty}"));
            }
            self.line(5, ".endLocalTable");
            let slot = self.slots.get(&id).copied();
            self.instructions(body, slot)?;
            if let Some(slot) = slot
                && self.syntax == Syntax::Folio
            {
                self.line(5, &format!(".debugSlot {slot}"));
            }
        }
        self.line(4, ".endFunction");
        Ok(())
    }

    fn instructions(&mut self, body: &PexFunction, slot: Option<usize>) -> Result<()> {
        let len = body.instructions.len();
        let targets = body
            .instructions
            .iter()
            .enumerate()
            .filter_map(|(i, instruction)| instruction.branch_target(i))
            .collect::<BTreeSet<_>>();
        let map = slot.and_then(|slot| self.file.debug_info.as_ref()?.functions.get(slot));
        self.line(5, ".code");
        for (i, instruction) in body.instructions.iter().enumerate() {
            if targets.contains(&i) {
                self.line(5, &format!("_label{i}:"));
            }
            let mut line = instruction.opcode.ck_name().to_owned();
            let target = instruction.branch_target(i);
            if instruction.opcode.is_branch() && target.is_none_or(|pc| pc > len) {
                return Err(AssemblyError::new(format!(
                    "invalid jump target at instruction {i}"
                )));
            }
            for (a, value) in instruction
                .arguments
                .iter()
                .chain(&instruction.variadic_arguments)
                .enumerate()
            {
                line.push(' ');
                if let Some(target) = target
                    && a + 1 == instruction.arguments.len()
                {
                    write!(line, "_label{target}").expect("String writes are infallible");
                } else {
                    line.push_str(&self.atoms.value(*value)?);
                }
            }
            if let Some(n) = map.and_then(|record| record.instruction_line_map.get(i)) {
                write!(line, " ;@line {n}").expect("String writes are infallible");
            }
            self.line(6, &line);
        }
        if targets.contains(&len) {
            self.line(5, &format!("_label{len}:"));
        }
        self.line(5, ".endCode");
        Ok(())
    }
}
