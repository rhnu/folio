//! Parse declarations in `PapyrusAssembler` order. The Folio preamble records only
//! information the CK syntax cannot express, never a second copy of the code.
use std::collections::BTreeSet;

use folio_format_pex::{
    PexDebugFunctionInfo, PexDebugFunctionType, PexDebugInfo, PexFile, PexFunction, PexHeader,
    PexLocal, PexObject, PexParameter, PexProperty, PexState, PexStringId, PexUserFlag,
    PexVariable, PexVersion, SKYRIM_WRITE_VERSION,
};

use super::{
    AssemblyError, Result, Syntax, code,
    text::{Line, Lines},
};

pub(super) fn listing(text: &str, syntax: Syntax) -> Result<PexFile> {
    let mut rows = Lines::new(text, syntax)?;
    let version = if syntax == Syntax::Folio {
        let format = rows.read(".fpas", 1..=1)?;
        if format.bare(0)? != "1" {
            return Err(format.error("unsupported Folio assembly format, expected .fpas 1"));
        }
        let line = rows.read(".version", 2..=2)?;
        PexVersion::new(line.number(0)?, line.number(1)?)
    } else {
        SKYRIM_WRITE_VERSION
    };
    rows.marker(".info")?;
    let source = rows.read(".source", 1..=1)?;
    let modified = rows.read(".modifyTime", 1..=1)?.number(0)?;
    let compiled = rows.read(".compileTime", 1..=1)?.number(0)?;
    let user = rows.read(".user", 1..=1)?;
    let computer = rows.read(".computer", 1..=1)?;
    rows.marker(".endInfo")?;

    let header = PexHeader::skyrim(
        compiled,
        source.quoted(0)?,
        user.quoted(0)?,
        computer.quoted(0)?,
    );
    let mut parser = Parser {
        rows,
        syntax,
        file: PexFile::new(header.with_version(version)),
        inline: BTreeSet::new(),
    };
    if syntax == Syntax::Folio {
        parser.preamble(modified)?;
    } else {
        parser.file.debug_info = Some(PexDebugInfo {
            modification_time: modified,
            functions: Vec::new(),
        });
    }
    parser.parse_tables()?;
    parser.rows.finish()?;
    if let Some(slot) = parser.inline.first() {
        return Err(AssemblyError::new(format!(
            "debug entry {slot} has no matching .debugSlot"
        )));
    }
    Ok(parser.file)
}

struct Parser {
    rows: Lines,
    syntax: Syntax,
    file: PexFile,
    /// Only unambiguous records are reconstructed from instruction annotations.
    inline: BTreeSet<usize>,
}

#[derive(Clone, Copy)]
enum Owner {
    State(PexStringId),
    Property(PexStringId),
}

impl Parser {
    fn preamble(&mut self, modified: u64) -> Result<()> {
        let line = self.rows.read(".layout", 1..=1)?;
        self.file.layout = serde_json::from_str(line.bare(0)?)
            .map_err(|cause| line.error("invalid .layout").because(cause))?;
        self.rows.marker(".stringTable")?;
        while !self.rows.at(".endStringTable") {
            let line = self.rows.read(".string", 2..=2)?;
            if line.number::<usize>(0)? != self.file.string_table().len() {
                return Err(line.error("expected consecutive string IDs starting at zero"));
            }
            self.file.push_string(line.quoted(1)?)?;
        }
        self.rows.marker(".endStringTable")?;
        if self.rows.at(".debugInfo") {
            self.rows.marker(".debugInfo")?;
            let mut functions = Vec::new();
            while !self.rows.at(".endDebugInfo") {
                let line = self.rows.read(".debug", 4..=usize::MAX)?;
                let instruction_line_map = if line.args.len() == 5 && line.bare(4)? == "inline" {
                    self.inline.insert(functions.len());
                    Vec::new()
                } else {
                    (4..line.args.len())
                        .map(|i| line.number(i))
                        .collect::<Result<_>>()?
                };
                functions.push(PexDebugFunctionInfo {
                    object_name: code::reference(&self.file, line.bare(0)?, &line)?,
                    state_name: code::reference(&self.file, line.bare(1)?, &line)?,
                    function_name: code::reference(&self.file, line.bare(2)?, &line)?,
                    function_type: PexDebugFunctionType::from_byte(line.number(3)?),
                    instruction_line_map,
                });
            }
            self.rows.marker(".endDebugInfo")?;
            self.file.debug_info = Some(PexDebugInfo {
                modification_time: modified,
                functions,
            });
        } else if modified != 0 {
            return Err(AssemblyError::new(
                "nonzero .modifyTime requires .debugInfo",
            ));
        }
        Ok(())
    }

    fn parse_tables(&mut self) -> Result<()> {
        self.rows.marker(".userFlagsRef")?;
        while !self.rows.at(".endUserFlagsRef") {
            let line = self.rows.read(".flag", 2..=2)?;
            let name = self.id(&line, 0)?;
            self.file.user_flags.push(PexUserFlag {
                name,
                bit_index: line.number(1)?,
            });
        }
        self.rows.marker(".endUserFlagsRef")?;
        self.rows.marker(".objectTable")?;
        while !self.rows.at(".endObjectTable") {
            let object = self.object()?;
            self.file.objects.push(object);
        }
        self.rows.marker(".endObjectTable")
    }

    fn id(&mut self, line: &Line, index: usize) -> Result<PexStringId> {
        let name = line.bare(index)?;
        if let Some(id) = name.strip_prefix('#')
            && self.syntax == Syntax::Folio
        {
            return code::reference(&self.file, id, line);
        }
        Ok(self.file.intern(name)?)
    }

    fn optional_id(&mut self, line: &Line, index: usize) -> Result<PexStringId> {
        if line.args.len() > index {
            self.id(line, index)
        } else {
            Ok(self.file.intern("")?)
        }
    }

    fn flags(&mut self) -> Result<u32> { self.rows.read(".userFlags", 1..=1)?.number(0) }

    fn doc(&mut self) -> Result<PexStringId> {
        let line = self.rows.read(".docString", 1..=1)?;
        if self.syntax == Syntax::Folio && !line.arg(0)?.quoted {
            return self.id(&line, 0);
        }
        Ok(self.file.intern(line.quoted(0)?)?)
    }

    fn object(&mut self) -> Result<PexObject> {
        let line = self.rows.read(".object", 1..=2)?;
        let name = self.id(&line, 0)?;
        let parent_class_name = self.optional_id(&line, 1)?;
        let user_flags = self.flags()?;
        let documentation_string = self.doc()?;
        let state = self.rows.read(".autoState", 0..=1)?;
        let auto_state_name = self.optional_id(&state, 0)?;

        let mut variables = Vec::new();
        self.rows.marker(".variableTable")?;
        while !self.rows.at(".endVariableTable") {
            let line = self.rows.read(".variable", 2..=2)?;
            let name = self.id(&line, 0)?;
            let type_name = self.id(&line, 1)?;
            let user_flags = self.flags()?;
            let value = self.rows.read(".initialValue", 1..=1)?;
            let default_value = code::value(&mut self.file, self.syntax, &value, value.arg(0)?)?;
            variables.push(PexVariable {
                name,
                type_name,
                user_flags,
                default_value,
            });
            self.rows.marker(".endVariable")?;
        }
        self.rows.marker(".endVariableTable")?;

        let mut properties = Vec::new();
        self.rows.marker(".propertyTable")?;
        while !self.rows.at(".endPropertyTable") {
            properties.push(self.property(name)?);
        }
        self.rows.marker(".endPropertyTable")?;

        let mut states = Vec::new();
        self.rows.marker(".stateTable")?;
        while !self.rows.at(".endStateTable") {
            let line = self.rows.read(".state", 0..=1)?;
            let state = self.optional_id(&line, 0)?;
            let mut functions = Vec::new();
            while !self.rows.at(".endState") {
                let (_, function) = self.function(name, Owner::State(state))?;
                functions.push(function);
            }
            self.rows.marker(".endState")?;
            states.push(PexState {
                name: state,
                functions,
            });
        }
        self.rows.marker(".endStateTable")?;
        self.rows.marker(".endObject")?;
        Ok(PexObject {
            name,
            parent_class_name,
            documentation_string,
            user_flags,
            auto_state_name,
            variables,
            properties,
            states,
        })
    }

    fn property(&mut self, object: PexStringId) -> Result<PexProperty> {
        let line = self.rows.read(".property", 2..=3)?;
        let name = self.id(&line, 0)?;
        let type_name = self.id(&line, 1)?;
        let is_auto = line.args.len() == 3;
        if is_auto && !line.bare(2)?.eq_ignore_ascii_case("auto") {
            return Err(line.error("expected auto on property declaration"));
        }
        let user_flags = self.flags()?;
        let documentation_string = self.doc()?;
        let mut property = PexProperty {
            name,
            type_name,
            documentation_string,
            user_flags,
            is_auto,
            is_readable: is_auto,
            is_writable: is_auto,
            auto_var: None,
            read_function: None,
            write_function: None,
        };
        if is_auto {
            let variable = self.rows.read(".autoVar", 1..=1)?;
            property.auto_var = Some(self.id(&variable, 0)?);
            if self.syntax == Syntax::Folio && self.rows.at(".access") {
                let line = self.rows.read(".access", 1..=1)?;
                let access = line.number::<u8>(0)?;
                if access > 3 {
                    return Err(line.error("invalid automatic property access mask"));
                }
                property.is_readable = access & 1 != 0;
                property.is_writable = access & 2 != 0;
            }
        } else {
            while self.rows.at(".function") {
                let (kind, function) = self.function(object, Owner::Property(name))?;
                match kind {
                    PexDebugFunctionType::Getter if !property.is_readable => {
                        property.read_function = Some(function);
                        property.is_readable = true;
                    },
                    PexDebugFunctionType::Setter if !property.is_writable => {
                        property.write_function = Some(function);
                        property.is_writable = true;
                    },
                    _ => return Err(line.error("duplicate property accessor")),
                }
            }
        }
        self.rows.marker(".endProperty")?;
        Ok(property)
    }

    fn function(
        &mut self,
        object: PexStringId,
        owner: Owner,
    ) -> Result<(PexDebugFunctionType, PexFunction)> {
        let line = self.rows.read(".function", 1..=3)?;
        let (name, kind) = match owner {
            Owner::State(_) => (self.id(&line, 0)?, PexDebugFunctionType::Normal),
            Owner::Property(name) => {
                let kind = match line.bare(0)?.to_ascii_lowercase().as_str() {
                    "get" => PexDebugFunctionType::Getter,
                    "set" => PexDebugFunctionType::Setter,
                    _ => return Err(line.error("expected get or set in .property")),
                };
                (name, kind)
            },
        };
        let mut is_native = false;
        let mut is_global = false;
        for i in 1..line.args.len() {
            match line.bare(i)?.to_ascii_lowercase().as_str() {
                "native" if !is_native => is_native = true,
                "static" | "global" if !is_global => is_global = true,
                flag => {
                    return Err(line.error(format!("unknown or duplicate function flag '{flag}'")));
                },
            }
        }
        let user_flags = self.flags()?;
        let documentation_string = self.doc()?;
        let result = self.rows.read(".return", 1..=1)?;
        let return_type_name = self.id(&result, 0)?;
        let mut parameters = Vec::new();
        self.rows.marker(".paramTable")?;
        while !self.rows.at(".endParamTable") {
            let param = self.rows.read(".param", 2..=2)?;
            parameters.push(PexParameter {
                name: self.id(&param, 0)?,
                type_name: self.id(&param, 1)?,
            });
        }
        self.rows.marker(".endParamTable")?;

        let mut locals = Vec::new();
        let mut instructions = Vec::new();
        let mut source = Vec::new();
        if !is_native || self.rows.at(".localTable") {
            self.rows.marker(".localTable")?;
            while !self.rows.at(".endLocalTable") {
                let local = self.rows.read(".local", 2..=2)?;
                locals.push(PexLocal {
                    name: self.id(&local, 0)?,
                    type_name: self.id(&local, 1)?,
                });
            }
            self.rows.marker(".endLocalTable")?;
            (instructions, source) =
                code::instructions(&mut self.rows, &mut self.file, self.syntax)?;
        }
        if self.syntax == Syntax::Ck {
            let state_name = match owner {
                Owner::State(state) => state,
                Owner::Property(_) => self.file.intern("")?,
            };
            if let Some(debug) = &mut self.file.debug_info {
                debug.functions.push(PexDebugFunctionInfo {
                    object_name: object,
                    state_name,
                    function_name: name,
                    function_type: kind,
                    instruction_line_map: source,
                });
            }
        } else if self.rows.at(".debugSlot") {
            let slot = self.rows.read(".debugSlot", 1..=1)?;
            let index = slot.number(0)?;
            let Some(debug) = self
                .file
                .debug_info
                .as_mut()
                .and_then(|d| d.functions.get_mut(index))
            else {
                return Err(slot.error("invalid debug entry"));
            };
            if !self.inline.remove(&index) {
                return Err(slot.error("duplicate .debugSlot or debug entry is not inline"));
            }
            debug.instruction_line_map = source;
        } else if !source.is_empty() {
            return Err(line.error("source line annotations require an inline .debugSlot in .fpas"));
        }
        self.rows.marker(".endFunction")?;
        Ok((
            kind,
            PexFunction {
                name,
                return_type_name,
                documentation_string,
                user_flags,
                is_global,
                is_native,
                parameters,
                locals,
                instructions,
            },
        ))
    }
}
