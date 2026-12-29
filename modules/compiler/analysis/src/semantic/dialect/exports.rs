//! The same exported surface supplies Papyrus binding and declaration tools.
use folio_format_declarations as declarations;

use super::{
    Access, Analysis, Arc, Entry, MemberInfo, MemberKind, ParameterDefault, PropertyForm,
    ScriptInfo, Type, World, base, display, key,
};

impl Entry {
    fn exported(&self) -> Option<MemberInfo> {
        if self.access != Access::Export || self.info.kind == MemberKind::Variable {
            return None;
        }
        let mut info = self.info.clone();
        info.ty = base(&info.ty).clone();
        for (_, ty, _) in &mut info.parameters {
            *ty = base(ty).clone();
        }
        if info.kind == MemberKind::Property {
            let readable = self.read == Some(Access::Export);
            let writable = self.write == Some(Access::Export);
            // The underlying property can remain mutable and automatic even
            // when the external interface exposes only a getter.
            if !readable && !writable {
                return None;
            }
            if !info.property.auto() || !readable || !writable {
                info.property = PropertyForm::Manual { readable, writable };
            }
        }
        Some(info)
    }
}

pub(super) fn project(world: &mut World) {
    for (name, unit) in &world.folio.units {
        if unit.module {
            continue;
        }
        let Some(script) = world.scripts.get_mut(&key(name)) else {
            continue;
        };
        let script = Arc::make_mut(script);
        for entry in unit.names.members.values() {
            if let Some(info) = entry.exported() {
                script.members.insert(key(&info.name), info);
            }
        }
        for ((state, _), entry) in &unit.names.states {
            if let Some(info) = entry.exported() {
                script
                    .states
                    .entry(key(state))
                    .or_default()
                    .insert(key(&info.name), info);
            }
        }
    }
}

fn member(info: &MemberInfo) -> declarations::Member {
    let parameters = info
        .parameters
        .iter()
        .map(|(name, ty, default)| declarations::Parameter {
            name: name.clone(),
            ty: display(ty),
            default: match default {
                ParameterDefault::Required => declarations::ParameterDefault::Required,
                ParameterDefault::Unknown => declarations::ParameterDefault::Unknown,
                ParameterDefault::Literal(value) => {
                    declarations::ParameterDefault::Literal(value.spelling().into())
                },
            },
        })
        .collect();
    let data = match info.kind {
        MemberKind::Function => declarations::MemberData::Function {
            return_type: (info.ty != Type::Void).then(|| display(&info.ty)),
            global: info.global,
            native: info.native,
            parameters,
        },
        MemberKind::Event => declarations::MemberData::Event {
            native: info.native,
            parameters,
        },
        MemberKind::Property => declarations::MemberData::Property {
            ty: display(&info.ty),
            access: match info.property {
                PropertyForm::Auto => declarations::PropertyAccess::Auto,
                PropertyForm::AutoReadOnly => declarations::PropertyAccess::AutoReadOnly,
                PropertyForm::Manual { readable, writable } => {
                    declarations::PropertyAccess::Manual { readable, writable }
                },
                PropertyForm::NotProperty => unreachable!("property has a recorded shape"),
            },
            initial_literal: None,
        },
        MemberKind::Variable | MemberKind::UnknownCallable => unreachable!("not a Folio export"),
    };
    declarations::Member {
        name: info.name.clone(),
        documentation: None,
        flags: Vec::new(),
        data,
    }
}

impl Analysis {
    pub(crate) fn folio_exports(&self) -> Vec<declarations::Script> {
        self.world
            .folio
            .units
            .iter()
            .filter(|(_, unit)| !unit.module)
            .filter_map(|(name, unit)| {
                let script: &ScriptInfo = self.world.exact_script(name)?;
                let hir = &self.units.get(&unit.id)?.script;
                Some(declarations::Script {
                    name: name.clone(),
                    parent: script.parent.clone(),
                    flags: hir.flags.clone(),
                    documentation: None,
                    is_native: false,
                    source: None,
                    imports: Vec::new(),
                    members: script.members.values().map(member).collect(),
                    states: hir
                        .states
                        .iter()
                        .map(|state| declarations::State {
                            name: state.name.clone(),
                            documentation: None,
                            auto: state.auto,
                            members: script
                                .states
                                .get(&key(&state.name))
                                .into_iter()
                                .flat_map(|table| table.values().map(member))
                                .collect(),
                        })
                        .collect(),
                })
            })
            .collect()
    }
}
