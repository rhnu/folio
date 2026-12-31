//! Recover source-visible names without changing storage identity or guessing defaults.
use std::collections::{HashMap, HashSet};

use folio_format_declarations::{
    Member, MemberData, MemberKind, ParameterDefault, PropertyAccess, Script,
};
use folio_format_pex::{
    PexFile, PexFunction, PexObject, PexOpcode, PexStringId, PexValue, PexVariable,
};
use folio_profiles::{FlagScope, TargetAbi};

use super::{Declarations, SKYRIM};

/// Keep signatures indexed separately from property names. PEX dependencies
/// can identify an unknown callable without supplying its declaration kind.
#[derive(Debug)]
pub(super) struct ScriptIndex<'a> {
    pub script: &'a Script,
    callables: HashMap<String, &'a Member>,
    pub properties: HashMap<String, &'a Member>,
    fields: HashMap<String, &'a Member>,
}

impl<'a> ScriptIndex<'a> {
    pub fn new(script: &'a Script) -> Self {
        let mut index = Self {
            script,
            callables: HashMap::new(),
            properties: HashMap::new(),
            fields: HashMap::new(),
        };
        let groups = std::iter::once(("", &script.members)).chain(
            script
                .states
                .iter()
                .map(|state| (state.name.as_str(), &state.members)),
        );
        for (state, members) in groups {
            for member in members {
                match member.kind() {
                    MemberKind::Function | MemberKind::Event | MemberKind::UnknownCallable => {
                        index.callables.insert(key(state, &member.name), member);
                    },
                    MemberKind::Property => {
                        index
                            .properties
                            .insert(member.name.to_ascii_lowercase(), member);
                    },
                    MemberKind::Variable => {
                        index
                            .fields
                            .insert(member.name.to_ascii_lowercase(), member);
                    },
                }
            }
        }
        index
    }
}

fn key(state: &str, name: &str) -> String {
    if state.is_empty() {
        name.to_ascii_lowercase()
    } else {
        format!("{state}.{name}").to_ascii_lowercase()
    }
}

#[derive(Clone, Copy)]
pub(super) struct Field<'a> {
    pub name: &'a str,
    pub ty: &'a str,
    pub variable: &'a PexVariable,
    pub auto: bool,
}

pub(super) struct Context<'a> {
    pub file: &'a PexFile,
    pub object: &'a PexObject,
    pub name: &'a str,
    pub parent: &'a str,
    // Ambiguous storage only invalidates declarations and bodies using it.
    fields: HashMap<String, Option<Field<'a>>>,
    properties: HashSet<String>,
    callables: HashSet<String>,
    pub declaration: Option<&'a ScriptIndex<'a>>,
    pub ambiguous_declarations: Vec<&'a str>,
    parents: Vec<&'a ScriptIndex<'a>>,
    flags: HashMap<u8, Option<&'a str>>,
}

pub(super) struct Signature<'a> {
    /// Recover defaults only after matching both types and parameter names.
    pub defaults: Option<&'a Member>,
    pub override_owner: Option<&'a str>,
    pub event: bool,
    pub uncertain_kind: bool,
}

impl<'a> Context<'a> {
    pub fn new(
        file: &'a PexFile,
        object: &'a PexObject,
        declarations: Option<&'a Declarations<'a>>,
    ) -> Result<Self, String> {
        let name = string(file, object.name)?;
        let parent = string(file, object.parent_class_name)?;
        let mut ambiguous_declarations = Vec::new();
        let mut lookup = |name: &'a str| {
            let entry = declarations?.scripts.get(&name.to_ascii_lowercase())?;
            if entry.is_none() {
                ambiguous_declarations.push(name);
            }
            entry.as_ref()
        };
        let declaration = lookup(name).filter(|index| {
            index
                .script
                .parent
                .as_deref()
                .unwrap_or_default()
                .eq_ignore_ascii_case(parent)
        });
        let mut parents = Vec::new();
        let mut seen = HashSet::from([name.to_ascii_lowercase()]);
        let mut next = lookup(parent);
        while let Some(script) = next {
            if !seen.insert(script.script.name.to_ascii_lowercase()) {
                break;
            }
            parents.push(script);
            next = script.script.parent.as_deref().and_then(&mut lookup);
        }
        let mut aliases = HashMap::new();
        let mut properties = HashSet::new();
        for property in &object.properties {
            let name = string(file, property.name)?;
            properties.insert(name.to_ascii_lowercase());
            if let Some(slot) = property.auto_var {
                aliases
                    .entry(string(file, slot)?.to_ascii_lowercase())
                    .and_modify(|value| *value = None)
                    .or_insert(Some(name));
            }
        }
        let mut fields = HashMap::new();
        for variable in &object.variables {
            let raw = string(file, variable.name)?;
            let key = raw.to_ascii_lowercase();
            let alias = aliases.get(&key);
            let ty = string(file, variable.type_name)?;
            let field = alias.copied().unwrap_or(Some(raw)).map(|name| Field {
                name,
                ty,
                variable,
                auto: alias.is_some(),
            });
            fields
                .entry(key)
                .and_modify(|value| *value = None)
                .or_insert(field);
        }
        let callables = object
            .states
            .iter()
            .filter(|state| file.resolve_string(state.name) == Some(""))
            .flat_map(|state| &state.functions)
            .filter_map(|function| file.resolve_string(function.name))
            .map(str::to_ascii_lowercase)
            .collect();
        let mut flags = HashMap::new();
        for flag in &file.user_flags {
            let name = string(file, flag.name)?;
            let entry = flags.entry(flag.bit_index).or_insert(Some(name));
            if entry.is_some_and(|previous| !name.eq_ignore_ascii_case(previous)) {
                *entry = None;
            }
        }
        Ok(Self {
            file,
            object,
            name,
            parent,
            fields,
            properties,
            callables,
            declaration,
            ambiguous_declarations,
            parents,
            flags,
        })
    }

    pub fn text(&self, id: PexStringId) -> Result<&'a str, String> { string(self.file, id) }

    pub fn field(&self, name: &str) -> Result<Option<&Field<'a>>, String> {
        self.fields
            .get(&name.to_ascii_lowercase())
            .map(|entry| {
                entry
                    .as_ref()
                    .ok_or_else(|| format!("ambiguous storage slot {name:?}"))
            })
            .transpose()
    }

    fn parent_value(&self, key: &str) -> Option<&'a Member> {
        self.parents.iter().find_map(|parent| {
            parent
                .fields
                .get(key)
                .or_else(|| parent.properties.get(key))
                .copied()
        })
    }

    /// A script qualifier is looked up after ordinary members. Named-state
    /// implementations participate in direct calls only, never as receivers.
    fn shadows_script(&self, key: &str) -> bool {
        self.fields
            .get(key)
            .is_some_and(|field| field.is_none_or(|f| !f.auto))
            || self.properties.contains(key)
            || self.callables.contains(key)
            || TargetAbi::SkyrimSe.is_state_method(key)
            || self.parents.iter().any(|parent| {
                parent.fields.contains_key(key)
                    || parent.properties.contains_key(key)
                    || parent.callables.contains_key(key)
            })
    }

    /// Papyrus resolves both a bare name and Self.name to a field first.
    /// A local variable can be bypassed with Self, a field cannot.
    pub fn resolve_self_property(&self, name: &str) -> Result<Option<&'a Member>, String> {
        let shadowed = || format!("a field shadows property {name:?} even through Self");
        if self.field(name)?.is_some_and(|field| !field.auto) {
            return Err(shadowed());
        }
        let key = name.to_ascii_lowercase();
        if self.properties.contains(&key) {
            return Ok(None);
        }
        let inherited = self.parent_value(&key);
        if inherited.is_some_and(|member| member.kind() == MemberKind::Variable) {
            return Err(shadowed());
        }
        Ok(inherited)
    }

    pub fn inherited_field(&self, name: &str) -> Result<Option<&'a Member>, String> {
        let key = name.to_ascii_lowercase();
        let inherited = self.parent_value(&key);
        if self.properties.contains(&key)
            || inherited.is_some_and(|member| member.kind() == MemberKind::Property)
        {
            return Err(format!("a property shadows inherited field {name:?}"));
        }
        Ok(inherited)
    }

    pub fn flags(&self, bits: u32, scope: FlagScope, auto: bool) -> Result<String, String> {
        let mut out = String::new();
        let mut remaining = bits;
        while remaining != 0 {
            let bit = u8::try_from(remaining.trailing_zeros())
                .expect("a u32 has at most 32 trailing zeros");
            remaining &= remaining - 1;
            let supplied = match self.flags.get(&bit) {
                Some(None) => return Err(format!("conflicting user flags at bit {bit}")),
                Some(Some(name)) => Some(*name),
                None => None,
            };
            let standard = SKYRIM.standard_flags().iter().find(|flag| flag.bit == bit);
            let name = if let Some(flag) = standard {
                if supplied.is_some_and(|name| !flag.name.eq_ignore_ascii_case(name)) {
                    return Err(format!("flag bit {bit} conflicts with {}", flag.name));
                }
                if !scope.accepts(flag.scopes, auto) {
                    return Err(format!("{} cannot be applied to {scope:?}", flag.name));
                }
                flag.name
            } else {
                supplied.ok_or_else(|| format!("unknown user flag at bit {bit}"))?
            };
            out.push(' ');
            out.push_str(identifier(name)?);
        }
        Ok(out)
    }

    fn parameter_names_match(&self, member: &Member, function: &PexFunction) -> bool {
        member
            .parameters()
            .iter()
            .zip(&function.parameters)
            .enumerate()
            .all(|(index, (declared, slot))| {
                self.file.resolve_string(slot.name).is_some_and(|raw| {
                    SKYRIM.parameter_name_matches(
                        TargetAbi::SkyrimSe.parameter_name(index, raw),
                        &declared.name,
                    )
                })
            })
    }

    pub fn signature(&self, state: &str, name: &str, function: &PexFunction) -> Signature<'a> {
        let matching =
            |member: &Member| {
                member.is_global() == function.is_global
                    && self
                        .file
                        .resolve_string(function.return_type_name)
                        .is_some_and(|ty| ty.eq_ignore_ascii_case(member.ty().unwrap_or("None")))
                    && member.parameters().len() == function.parameters.len()
                    && member.parameters().iter().zip(&function.parameters).all(
                        |(expected, actual)| {
                            self.file
                                .resolve_string(actual.type_name)
                                .is_some_and(|ty| ty.eq_ignore_ascii_case(&expected.ty))
                        },
                    )
            };
        let direct = self
            .declaration
            .and_then(|index| index.callables.get(&key(state, name)).copied());
        // An unclassified PEX callable can have reliable parameter facts.
        // Use the nearest matching evidence for each fact independently.
        let folded = name.to_ascii_lowercase();
        let inherited = self
            .declaration
            .filter(|_| !state.is_empty())
            .into_iter()
            .chain(self.parents.iter().copied())
            .filter(|_| !function.is_global)
            .filter_map(|index| {
                Some((
                    Some(index.script.name.as_str()),
                    *index.callables.get(&folded)?,
                ))
            });
        let mut override_owner = None;
        let mut kind = None;
        let mut defaults = None;
        let mut labels_match = true;
        for (owner, member) in direct
            .map(|member| (None, member))
            .into_iter()
            .chain(inherited)
        {
            if !matching(member) || (owner.is_none() && member.is_native() != function.is_native) {
                break;
            }
            let classified = member.kind() != MemberKind::UnknownCallable;
            if defaults.is_none() && labels_match {
                labels_match = self.parameter_names_match(member, function);
                if labels_match
                    && member
                        .parameters()
                        .iter()
                        .any(|parameter| parameter.default != ParameterDefault::Unknown)
                {
                    defaults = Some(member);
                    override_owner = owner;
                }
            }
            if classified {
                kind = Some(member.kind());
                break;
            }
        }
        let can_be_event = !function.is_global
            && self
                .file
                .resolve_string(function.return_type_name)
                .is_some_and(is_void);
        let lifecycle =
            can_be_event && function.parameters.is_empty() && SKYRIM.is_state_callback(name);
        let event = lifecycle || kind == Some(MemberKind::Event);
        Signature {
            defaults,
            override_owner,
            event,
            uncertain_kind: can_be_event && kind.is_none() && !lifecycle,
        }
    }
}

fn string(file: &PexFile, id: PexStringId) -> Result<&str, String> {
    file.resolve_string(id)
        .ok_or_else(|| format!("unknown string table index {}", id.index()))
}

pub(super) fn identifier(name: &str) -> Result<&str, String> {
    if SKYRIM.is_identifier(name) {
        Ok(name)
    } else {
        Err(format!("{name:?} is not a Papyrus identifier"))
    }
}

pub(super) fn is_void(ty: &str) -> bool { ty.eq_ignore_ascii_case("None") }

pub(super) fn source_type(ty: &str) -> Result<String, String> {
    let (element, array) = SKYRIM
        .type_shape(ty)
        .ok_or_else(|| format!("invalid Papyrus type {ty:?}"))?;
    let spelling = ["Bool", "Int", "Float", "String"]
        .into_iter()
        .find(|spelling| spelling.eq_ignore_ascii_case(element))
        .unwrap_or(element);
    Ok(if array {
        format!("{spelling}[]")
    } else {
        spelling.into()
    })
}

pub(super) fn literal(file: &PexFile, value: PexValue) -> Result<String, String> {
    Ok(match value {
        PexValue::None => "None".to_owned(),
        PexValue::Bool(b) => if b { "True" } else { "False" }.to_owned(),
        PexValue::Integer(i32::MIN) => "0x80000000".to_owned(),
        PexValue::Integer(n) => n.to_string(),
        PexValue::Float(n) => {
            if !n.is_finite() {
                return Err(format!(
                    "float bits 0x{:08X} have no PSC literal",
                    n.to_bits()
                ));
            }
            let mut text = n.to_string();
            if !text.contains('.') {
                text.push_str(".0");
            }
            text
        },
        PexValue::String(id) => {
            let mut out = String::from("\"");
            for ch in string(file, id)?.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\r' => out.push_str("\\r"),
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    '\0' => return Err("a string contains an embedded NUL byte".into()),
                    ch => out.push(ch),
                }
            }
            out.push('"');
            out
        },
        PexValue::Identifier(id) => return Err(format!("{} is not a literal", string(file, id)?)),
    })
}

/// Locals and anonymous parameters can use generated source aliases. Persistent
/// fields and known parameter labels must retain their source names.
pub(super) struct Slot {
    pub name: String,
    pub ty: String,
    pub temporary: bool,
}

pub(super) struct Frame<'a> {
    pub context: &'a Context<'a>,
    pub function: &'a PexFunction,
    pub slots: Vec<Slot>,
    pub original_names: Vec<(String, String)>,
    pub inherited: HashMap<String, Inherited<'a>>,
    by_key: HashMap<String, usize>,
    reserved: HashSet<String>,
}

pub(super) struct Inherited<'a> {
    pub name: String,
    pub ty: Option<&'a str>,
}

impl<'a> Frame<'a> {
    pub fn new(context: &'a Context<'a>, function: &'a PexFunction) -> Result<Self, String> {
        let mut frame = Self {
            context,
            function,
            slots: Vec::with_capacity(function.parameters.len() + function.locals.len()),
            original_names: Vec::new(),
            inherited: HashMap::new(),
            by_key: HashMap::new(),
            reserved: HashSet::new(),
        };
        frame.reserve_qualifiers()?;
        frame.parameters()?;
        for (index, local) in function.locals.iter().enumerate() {
            let raw = context.text(local.name)?;
            let name = raw.to_ascii_lowercase();
            let temporary = name.starts_with("::temp") || name.starts_with("::folio_temp");
            let ty = context.text(local.type_name)?;
            let spelling = if is_void(ty) {
                String::from("None")
            } else {
                source_type(ty)?
            };
            let preferred = if SKYRIM.is_identifier(raw) {
                raw.to_owned()
            } else if temporary {
                format!("temp{index}")
            } else if let Some(rest) = raw
                .strip_prefix("::mangled_")
                .filter(|id| SKYRIM.is_identifier(id))
            {
                rest.to_owned()
            } else {
                format!("local{index}")
            };
            let name = frame.reserve(&preferred);
            frame.insert(raw, name, spelling, temporary)?;
        }
        if !context.parent.is_empty() {
            frame.collect_inherited()?;
        }
        Ok(frame)
    }

    /// All recovered locals are declared at function entry. Reserve script
    /// names even if a local originally lived in a disjoint lexical scope.
    fn reserve_qualifiers(&mut self) -> Result<(), String> {
        for instruction in &self.function.instructions {
            if instruction.opcode == PexOpcode::CallStatic
                && let Some(PexValue::Identifier(id)) = instruction.arguments.first()
            {
                let name = self.context.text(*id)?;
                let key = name.to_ascii_lowercase();
                if self.reserved.contains(&key) {
                    continue;
                }
                if self.context.shadows_script(&key) {
                    return Err(format!("a member shadows static call qualifier {name:?}"));
                }
                self.reserved.insert(key);
            }
        }
        Ok(())
    }

    fn parameters(&mut self) -> Result<(), String> {
        // Claim known labels before generating any positional alias. Renaming
        // one of these labels would redirect or break named arguments.
        let mut parameters = Vec::with_capacity(self.function.parameters.len());
        for (index, parameter) in self.function.parameters.iter().enumerate() {
            let raw = self.context.text(parameter.name)?;
            let decoded = TargetAbi::SkyrimSe.parameter_name(index, raw);
            let ty = source_type(self.context.text(parameter.type_name)?)?;
            let label = SKYRIM.is_identifier(decoded).then_some(decoded);
            if let Some(name) = label
                && !self.reserved.insert(name.to_ascii_lowercase())
            {
                return Err(format!(
                    "parameter {name:?} conflicts with a static call qualifier or another parameter"
                ));
            }
            parameters.push((raw, label, ty));
        }
        for (index, (raw, label, ty)) in parameters.into_iter().enumerate() {
            let name = label.map_or_else(|| self.reserve(&format!("arg{index}")), str::to_owned);
            self.insert(raw, name, ty, false)?;
        }
        Ok(())
    }

    /// A decoded parameter can shadow an object slot in the recovered PSC.
    pub fn field_name(&self, name: &str) -> String {
        if self.reserved.contains(&name.to_ascii_lowercase()) {
            format!("Self.{name}")
        } else {
            name.to_owned()
        }
    }

    /// Inherited Auto storage is omitted from a child's variable table.
    /// CK still references its canonical `::Property_var` slot directly. Only
    /// decode that exact ABI shape if no frame or object slot owns the name.
    fn collect_inherited(&mut self) -> Result<(), String> {
        for value in self.function.instructions.iter().flat_map(|instruction| {
            instruction
                .arguments
                .iter()
                .chain(&instruction.variadic_arguments)
        }) {
            let PexValue::Identifier(id) = *value else {
                continue;
            };
            let slot = self.context.text(id)?;
            let Some(name) = TargetAbi::SkyrimSe.auto_property_name(slot) else {
                continue;
            };
            let key = slot.to_ascii_lowercase();
            if self.context.fields.contains_key(&key)
                || self.inherited.contains_key(&key)
                || self.by_key.contains_key(&key)
            {
                continue;
            }
            let visible = name.to_ascii_lowercase();
            if self.context.properties.contains(&visible) {
                return Err(format!(
                    "inherited slot {slot:?} would alias a different property"
                ));
            }
            let declaration = self.context.resolve_self_property(name)?;
            let (name, ty) = match declaration {
                Some(Member {
                    name,
                    data:
                        MemberData::Property {
                            ty,
                            access: PropertyAccess::Auto,
                            ..
                        },
                    ..
                }) => (name.as_str(), Some(ty.as_str())),
                Some(_) => {
                    return Err(format!(
                        "inherited slot {slot:?} does not match an Auto property"
                    ));
                },
                None => (name, None),
            };
            let name = if self.reserved.insert(visible) {
                name.to_owned()
            } else {
                format!("Self.{name}")
            };
            self.inherited.insert(key, Inherited { name, ty });
        }
        Ok(())
    }

    fn insert(
        &mut self,
        raw: &str,
        name: String,
        ty: String,
        temporary: bool,
    ) -> Result<(), String> {
        let key = raw.to_ascii_lowercase();
        let id = self.slots.len();
        if self.by_key.insert(key, id).is_some() {
            return Err(format!("ambiguous frame slot {raw:?}"));
        }
        if !temporary && !is_void(&ty) && name != raw {
            self.original_names.push((raw.to_owned(), name.clone()));
        }
        self.slots.push(Slot {
            name,
            ty,
            temporary,
        });
        Ok(())
    }

    pub fn reserve(&mut self, preferred: &str) -> String {
        let mut name = preferred.to_owned();
        let mut suffix = 1usize;
        while self.context.fields.contains_key(&name.to_ascii_lowercase())
            || self.context.properties.contains(&name.to_ascii_lowercase())
            || !self.reserved.insert(name.to_ascii_lowercase())
        {
            suffix += 1;
            name = format!("{preferred}_{suffix}");
        }
        name
    }

    pub fn slot(&self, name: &str) -> Option<usize> {
        self.by_key.get(&name.to_ascii_lowercase()).copied()
    }
}
