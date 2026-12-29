//! Recover Skyrim Papyrus source from a PEX object or a single member.
//!
//! Source recovery is independent of project resolution. Matching declaration facts
//! can restore information that does not survive compilation. Unrepresentable
//! members are retained as disassembly in an explicitly incomplete reading copy.

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write,
};

use folio_format_declarations::Script;
use folio_format_pex::{PexFile, PexFunction, PexMemberId, PexValue};
use folio_papyrus::PapyrusDialect;
use serde::Serialize;

mod expr;
mod flow;
mod instructions;
mod script;
mod symbols;

const SKYRIM: PapyrusDialect = PapyrusDialect::Skyrim;

/// Whole-script evidence. Competing declarations cannot supply defaults or kinds.
#[derive(Debug, Default)]
pub struct Declarations<'a> {
    scripts: HashMap<String, Option<symbols::ScriptIndex<'a>>>,
}

impl<'a> FromIterator<&'a Script> for Declarations<'a> {
    fn from_iter<I: IntoIterator<Item = &'a Script>>(scripts: I) -> Self {
        let mut result = Self::default();
        for script in scripts {
            result
                .scripts
                .entry(script.name.to_ascii_lowercase())
                .and_modify(|entry| *entry = None)
                .or_insert_with(|| Some(symbols::ScriptIndex::new(script)));
        }
        result
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DecompileOptions<'a> {
    /// Index of the object for full-script recovery. A member selects its own object.
    pub object: usize,
    pub member: Option<PexMemberId>,
    /// Show the instructions that produced each source statement.
    pub annotate: bool,
    pub declarations: Option<&'a Declarations<'a>>,
}

/// One generated source line can cover multiple noncontiguous ranges after folding.
#[derive(Debug, Clone, Serialize)]
pub struct SourceMapping {
    pub member: String,
    /// One-based physical line in the returned source.
    pub source_line: usize,
    /// Zero-based, half-open instruction interval in the original member.
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Serialize)]
pub struct Decompiled {
    pub source: String,
    /// All executable bodies were recovered. This does not check external dependencies.
    pub complete: bool,
    pub warnings: Vec<String>,
    pub mappings: Vec<SourceMapping>,
}

/// Recover a full script or a fragment containing one callable declaration.
///
/// # Errors
/// Returns an error for a missing selection or an unreadable object header.
/// Local failures leave the other members available in the returned reading copy.
pub fn decompile(file: &PexFile, options: &DecompileOptions<'_>) -> Result<Decompiled, String> {
    let index = options
        .member
        .map_or(options.object, |member| member.object);
    let mut decompiler = MemberDecompiler::new(file, index, options.declarations)?;
    decompiler.annotate = options.annotate;
    let result = if let Some(member) = options.member {
        decompiler.recover(member)?
    } else {
        let mut output = decompiler.output();
        script::script(&decompiler.context, &mut output);
        output.finish()
    };
    tracing::debug!(
        object = index,
        single = options.member.is_some(),
        complete = result.complete,
        warnings = result.warnings.len(),
        mappings = result.mappings.len(),
        "decompiled PEX"
    );
    Ok(result)
}

/// Reuse the same storage identities and declaration contracts when comparing
/// several members of one object. Bodies are recovered only when requested.
pub(crate) struct MemberDecompiler<'a> {
    context: symbols::Context<'a>,
    object: usize,
    annotate: bool,
}

impl<'a> MemberDecompiler<'a> {
    pub(crate) fn new(
        file: &'a PexFile,
        object: usize,
        declarations: Option<&'a Declarations<'a>>,
    ) -> Result<Self, String> {
        let script = file
            .objects
            .get(object)
            .ok_or_else(|| format!("PEX object {object} does not exist"))?;
        Ok(Self {
            context: symbols::Context::new(file, script, declarations)?,
            object,
            annotate: false,
        })
    }

    fn output(&self) -> Output {
        let mut output = Output::new(self.annotate);
        for name in &self.context.ambiguous_declarations {
            output.warning(format!(
                "multiple declarations of {name:?}, ignoring conflicting evidence for source recovery"
            ));
        }
        if self.context.file.layout.has_legacy_text() {
            output.warning(
                "The PEX contains non-UTF-8 text. Check the decoded strings before recompiling."
                    .into(),
            );
        }
        if !self.context.file.is_complete() {
            output.incomplete(0, "partially decoded PEX input".into());
        }
        output
    }

    pub(crate) fn recover(&self, id: PexMemberId) -> Result<Decompiled, String> {
        let function = self
            .context
            .file
            .function(id)
            .filter(|_| id.object == self.object)
            .ok_or_else(|| format!("invalid PEX member {id:?}"))?;
        let mut output = self.output();
        script::member(&self.context, id.kind, function, 0, &mut output);
        Ok(output.finish())
    }
}

struct Output {
    result: Decompiled,
    lines: usize,
    annotate: bool,
    notices: BTreeSet<&'static str>,
}

impl Output {
    fn new(annotate: bool) -> Self {
        Self {
            result: Decompiled {
                source: String::new(),
                complete: true,
                warnings: Vec::new(),
                mappings: Vec::new(),
            },
            lines: 0,
            annotate,
            notices: BTreeSet::new(),
        }
    }

    fn line(&mut self, indent: usize, text: &str) {
        if !text.is_empty() {
            for _ in 0..indent {
                self.result.source.push_str("    ");
            }
        }
        self.result.source.push_str(text);
        self.result.source.push('\n');
        self.lines += 1 + text.bytes().filter(|&b| b == b'\n').count();
    }

    fn separate(&mut self) {
        if self.lines != 0 && !self.result.source.ends_with("\n\n") {
            self.line(0, "");
        }
    }

    fn warning(&mut self, message: String) { self.result.warnings.push(message); }

    fn incomplete(&mut self, indent: usize, message: String) {
        self.result.complete = false;
        self.line(
            indent,
            &format!("; Not recovered: {}", clean_comment(&message)),
        );
        self.warning(message);
    }

    fn finish(mut self) -> Decompiled {
        self.result
            .warnings
            .extend(self.notices.into_iter().map(str::to_owned));
        if !self.result.complete {
            // Do not let a fragment with missing behavior silently become a valid script.
            self.result.source.insert_str(
                0,
                "; Incomplete decompilation. Inspect the annotated instructions before editing.\n",
            );
            for mapping in &mut self.result.mappings {
                mapping.source_line += 1;
            }
        }
        self.result
    }
}

fn clean_comment(text: &str) -> String { text.replace(['\n', '\r', '\0'], " ") }

/// Instructions in comments stay on one physical line, even with arbitrary PEX strings.
fn instruction_text(file: &PexFile, function: &PexFunction, pc: usize) -> String {
    let instruction = &function.instructions[pc];
    let mut text = format!("; [{pc}] {}", instruction.opcode.name());
    for value in instruction
        .arguments
        .iter()
        .chain(&instruction.variadic_arguments)
    {
        text.push(' ');
        match *value {
            PexValue::Identifier(id) => {
                if let Some(name) = file.resolve_string(id) {
                    text.push_str(&clean_comment(name));
                } else {
                    write!(text, "<identifier #{}>", id.index())
                        .expect("writing to a string cannot fail");
                }
            },
            PexValue::String(id) => {
                if let Some(string) = file.resolve_string(id) {
                    write!(text, "{string:?}").expect("writing to a string cannot fail");
                } else {
                    write!(text, "<string #{}>", id.index())
                        .expect("writing to a string cannot fail");
                }
            },
            PexValue::None => text.push_str("None"),
            PexValue::Integer(value) => text.push_str(&value.to_string()),
            PexValue::Float(value) => {
                write!(text, "{value:?}").expect("writing to a string cannot fail");
            },
            PexValue::Bool(value) => text.push_str(if value { "True" } else { "False" }),
        }
    }
    text
}

/// Bind generated statements to original bytecode, not to advisory debug line numbers.
struct MemberOutput<'a> {
    file: &'a PexFile,
    function: &'a PexFunction,
    member: &'a str,
    output: &'a mut Output,
}

impl MemberOutput<'_> {
    fn emit(&mut self, indent: usize, text: &str, pcs: &[usize]) {
        if self.output.annotate {
            for &pc in pcs {
                self.output
                    .line(indent, &instruction_text(self.file, self.function, pc));
            }
        }
        let line = self.output.lines + 1;
        self.output.line(indent, text);
        self.map(line, pcs);
    }

    fn map(&mut self, source_line: usize, pcs: &[usize]) {
        for &pc in pcs {
            let mappings = &mut self.output.result.mappings;
            if let Some(last) = mappings.last_mut()
                && last.source_line == source_line
                && last.end == pc
            {
                last.end += 1;
            } else {
                mappings.push(SourceMapping {
                    member: self.member.into(),
                    source_line,
                    start: pc,
                    end: pc + 1,
                });
            }
        }
    }

    fn assembly(&mut self, indent: usize, pcs: impl IntoIterator<Item = usize>) {
        for pc in pcs {
            self.output
                .line(indent, &instruction_text(self.file, self.function, pc));
            self.map(self.output.lines, &[pc]);
        }
    }
}

#[cfg(test)]
mod tests;
