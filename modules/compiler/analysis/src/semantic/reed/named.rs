//! Compile-time declarations share the ordinary member namespace. Only their
//! literal values or checked SDK calls reach executable bodies.
use super::{
    Access, AnalysisCancelled, BTreeMap, Constant, ConstantValue, Entry, Facts, HashSet,
    MemberInfo, MemberKind, Part, Program, PropertyForm, Symbol, Type, World, assignable, ast,
    check_type, checkpoint, constants, nullable, signatures, span,
};

#[derive(PartialEq, Eq)]
pub(super) struct FormLookup {
    pub id: Constant,
    pub plugin: Constant,
}

impl Entry {
    pub(super) fn named(
        part: Part<'_>,
        name: &ast::Name,
        access: Access,
        symbol: Symbol,
        ty: Type,
    ) -> Self {
        Self {
            symbol,
            access,
            read: Some(access),
            write: None,
            constant: None,
            inline: None,
            info: MemberInfo {
                name: name.text.clone(),
                ty,
                kind: MemberKind::Variable,
                global: true,
                native: false,
                parameters: Vec::new(),
                property: PropertyForm::NotProperty,
                definition: Some(part.at(name)),
            },
        }
    }
}

impl World {
    pub(super) fn variants(&self, ty: &Type) -> Option<&BTreeMap<String, Entry>> {
        let Type::Enum { owner, name, .. } = ty else {
            return None;
        };
        self.reed.units.get(owner)?.names.enums.get(name)
    }

    /// Uninitialized slots contain 0 on Skyrim. Open masks admit any bits.
    pub(super) fn permits_zero(&self, ty: &Type) -> bool {
        !matches!(ty, Type::Enum { flags: false, .. })
            || self.variants(ty).is_some_and(|entries| {
                entries.values().any(|v| {
                    matches!(
                        v.constant.as_ref().and_then(Constant::value),
                        Some(ConstantValue::Int(0))
                    )
                })
            })
    }

    /// Synthetic calls require the selected API, including its dispatch and result.
    /// Local declarations and import aliases cannot redirect a compiler operation.
    pub(super) fn sdk_function(
        &self,
        script: &str,
        name: &str,
        parameters: &[Type],
        result: &Type,
    ) -> Option<Entry> {
        self.sdk_member(script, name, parameters, result, true)
    }

    pub(super) fn sdk_member(
        &self,
        script: &str,
        name: &str,
        parameters: &[Type],
        result: &Type,
        global: bool,
    ) -> Option<Entry> {
        let mut entry = self.entry(script, name, true)?;
        let info = &entry.info;
        // Match the Papyrus ABI. A stricter SDK result still satisfies a
        // nullable operation. Keep actual parameter restrictions for binding.
        let matches = entry.owner() == script
            && entry.access == Access::Export
            && info.global == global
            && info.kind == MemberKind::Function
            && super::base(&info.ty) == super::base(result)
            && assignable(self, &info.ty, result)
            && info
                .parameters
                .iter()
                .map(|(_, ty, _)| super::base(ty))
                .eq(parameters.iter().map(super::base));
        if matches {
            entry.info.ty.clone_from(result);
            Some(entry)
        } else {
            None
        }
    }
}

impl Program<'_> {
    pub(super) fn enumerations(
        &self,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        for &part in &self.parts {
            for member in &part.fragment.members {
                let ast::MemberKind::Enum {
                    flags,
                    base,
                    variants,
                } = &member.kind
                else {
                    continue;
                };
                checkpoint(cancelled)?;
                let name = &member.name.text;
                let at = part.at(&member.name);
                let access = visibility(part, member, facts);
                if matches!(name.as_str(), "Int" | "Float" | "Bool" | "String") {
                    facts.error(
                        at,
                        "reed.reserved-name",
                        "an enumeration cannot shadow a built-in type",
                    );
                }
                if base.name.text != "Int" || base.nullable || base.array {
                    facts.error(
                        span(part.file, base.range),
                        "reed.enum-base",
                        "an enum or flags declaration requires Int as its underlying type",
                    );
                }
                let ty = Type::Enum {
                    owner: part.name().into(),
                    name: name.clone(),
                    flags: *flags,
                };
                let symbol = Symbol::Enum {
                    script: part.name().into(),
                    name: name.clone(),
                };
                let entry = Entry::named(part, &member.name, access, symbol.clone(), ty.clone());
                if !signatures::insert(world, part, None, entry, facts) {
                    continue;
                }
                facts.declare(at, symbol, ty.clone());
                let mut entries = BTreeMap::new();
                let mut values = HashSet::new();
                for variant in variants {
                    checkpoint(cancelled)?;
                    let site = part.at(&variant.name);
                    let value = constants::evaluate(&variant.value, &mut |_, _| None);
                    let Some(value) = value.filter(|v| v.ty == Type::Int) else {
                        facts.error(
                            span(part.file, variant.value.range),
                            "reed.enum-value",
                            "expected a constant Int expression using literals",
                        );
                        continue;
                    };
                    let Some(ConstantValue::Int(number)) = value.value.value() else {
                        continue;
                    };
                    if *flags && number.count_ones() > 1 {
                        facts.error(site, "reed.flag-bit", "a flag must be zero or a single bit");
                    }
                    if !values.insert(*number) {
                        facts.error(
                            site,
                            "reed.duplicate-enum-value",
                            format!("{name} already contains the value {number}"),
                        );
                    }
                    let key = variant.name.text.clone();
                    let symbol = Symbol::Variant {
                        script: part.name().into(),
                        enumeration: name.clone(),
                        name: key.clone(),
                    };
                    let mut item =
                        Entry::named(part, &variant.name, access, symbol.clone(), ty.clone());
                    item.constant = Some(value.value);
                    if let Some(previous) = entries.insert(key, item) {
                        facts.conflict(
                            site,
                            "reed.duplicate-variant",
                            "duplicate enumeration member",
                            previous.info.definition,
                        );
                    }
                    facts.declare(site, symbol, ty.clone());
                }
                world
                    .reed
                    .units
                    .get_mut(part.name())
                    .expect("collected owner")
                    .names
                    .enums
                    .insert(name.clone(), entries);
            }
        }
        Ok(())
    }

    pub(super) fn forms(
        &self,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        for &part in &self.parts {
            for member in &part.fragment.members {
                let ast::MemberKind::Form { ty, plugin, id } = &member.kind else {
                    continue;
                };
                checkpoint(cancelled)?;
                let access = visibility(part, member, facts);
                let at = part.at(&member.name);
                let target = check_type(world, part.scope(world), part.file, ty, facts);
                let form = Type::Script("Form".into());
                if target != Type::Error
                    && (!matches!(target, Type::Script(_)) || !assignable(world, &target, &form))
                {
                    facts.error(
                        span(part.file, ty.range),
                        "reed.form-type",
                        "specify Form or a script derived from Form, without ? or []",
                    );
                }
                if world
                    .sdk_function(
                        "Game",
                        "GetFormFromFile",
                        &[Type::Int, Type::String],
                        &nullable(form),
                    )
                    .is_none()
                {
                    facts.error(at, "reed.form-api", "a form reference requires Game.GetFormFromFile(Int, String) returning Form from the selected SDK");
                }
                let plugin_value =
                    constants::initializer(world, part, facts, plugin, &Type::String);
                let id_value = constants::initializer(world, part, facts, id, &Type::Int);
                let (Some(plugin_value), Some(id_value)) = (plugin_value, id_value) else {
                    continue;
                };
                if !matches!(plugin_value.value(), Some(ConstantValue::String(s)) if plugin_name(s))
                {
                    facts.error(
                        span(part.file, plugin.range),
                        "reed.form-plugin",
                        "expected a plugin filename ending in .esp, .esm or .esl",
                    );
                }
                if !matches!(id_value.value(), Some(ConstantValue::Int(1..=0x00FF_FFFF))) {
                    facts.error(
                        span(part.file, id.range),
                        "reed.form-id",
                        "use a plugin-local FormID from 1 through 0xFFFFFF without load-order bits",
                    );
                }
                let name = member.name.text.clone();
                let symbol = Symbol::Form {
                    script: part.name().into(),
                    name: name.clone(),
                };
                let ty = nullable(target);
                let entry = Entry::named(part, &member.name, access, symbol.clone(), ty.clone());
                if signatures::insert(world, part, None, entry, facts) {
                    facts.declare(at, symbol, ty);
                    world
                        .reed
                        .units
                        .get_mut(part.name())
                        .expect("collected owner")
                        .names
                        .forms
                        .insert(
                            name,
                            FormLookup {
                                id: id_value,
                                plugin: plugin_value,
                            },
                        );
                }
            }
        }
        Ok(())
    }
}

fn visibility(part: Part<'_>, member: &ast::Member, facts: &mut Facts) -> Access {
    signatures::modifiers(part, &member.modifiers, &["pub", "private"], &[], facts);
    Access::explicit(&member.modifiers).unwrap_or(Access::Private)
}

fn plugin_name(s: &str) -> bool {
    s.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.trim().is_empty()
            && !stem.contains(['/', '\\', ':'])
            && !s.chars().any(char::is_control)
            && ["esp", "esm", "esl"]
                .iter()
                .any(|suffix| ext.eq_ignore_ascii_case(suffix))
    })
}
