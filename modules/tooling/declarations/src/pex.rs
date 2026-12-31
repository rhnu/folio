//! Pure conversion of Skyrim PEX binaries into the API facts they actually retain.

use std::collections::HashSet;

use folio_format_declarations::{
    Member, MemberData, Parameter, ParameterDefault, PropertyAccess, Script, State, ValidatedBundle,
};
use folio_format_pex::{PexFile, PexFunction, PexTarget};
use folio_papyrus::PapyrusDialect;

use crate::{GenerationError, GenerationOptions, digest_input, error};

/// One binary and its directory-relative path; no filesystem access occurs here.
pub struct PexInput<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
}

/// Converted API plus exact binary file for each script in bundle order.
pub struct ExtractedPex {
    pub bundle: ValidatedBundle,
    pub paths: Vec<String>,
}

/// Decode every object as one script, preserving PEX's callable ambiguity.
/// # Errors
/// Returns an error for malformed or unsupported PEX, empty inputs, or invalid recovered declarations.
pub fn extract_pex(
    options: GenerationOptions<'_>,
    inputs: &[PexInput<'_>],
) -> Result<ExtractedPex, GenerationError> {
    let mut sorted = inputs.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.path.cmp(right.path));
    let mut digest = blake3::Hasher::new();
    let mut scripts = Vec::new();
    for input in sorted {
        digest_input(&mut digest, input.path, input.bytes);
        let file = PexFile::read_external(input.bytes).map_err(|cause| GenerationError::Pex {
            path: input.path.into(),
            cause,
        })?;
        let source_dialect = match file.target() {
            PexTarget::Skyrim => PapyrusDialect::Skyrim,
        };
        if source_dialect != options.dialect {
            return Err(error(
                input.path,
                "PEX API is incompatible with the project dialect",
            ));
        }
        let warnings = file.debug_warnings().count();
        if warnings > 0 {
            tracing::warn!(
                source = options.source,
                path = input.path,
                warnings,
                "inconsistent PEX debug mappings ignored during API extraction"
            );
        }
        for object in &file.objects {
            let script = project_pex_object(&file, object)
                .map_err(|err| error(input.path, err.to_string()))?;
            scripts.push((script, input.path.to_owned()));
        }
    }
    if scripts.is_empty() {
        return Err(error(
            options.source,
            "PEX dependency contains no script objects",
        ));
    }
    scripts.sort_by_key(|(script, _)| script.name.to_ascii_lowercase());
    let (scripts, paths): (Vec<_>, Vec<_>) = scripts.into_iter().unzip();
    let bundle = options.bundle(digest.finalize(), scripts)?;
    tracing::info!(
        source = options.source,
        scripts = bundle.scripts.len(),
        "extracted PEX declarations"
    );
    Ok(ExtractedPex { bundle, paths })
}

/// Recover declaration facts without requiring source or valid debug mappings.
/// # Errors
/// Rejects unresolved names and inconsistent property contracts.
pub fn project_pex_object(
    file: &PexFile,
    object: &folio_format_pex::PexObject,
) -> Result<Script, GenerationError> {
    let name = string(file, object.name)?.to_owned();
    let parent = string(file, object.parent_class_name)?;
    let auto_state = string(file, object.auto_state_name)?;
    let mut members = Vec::new();
    let mut states = Vec::new();
    // A PEX string table may contain several IDs for the same Papyrus name.
    let backing = object
        .properties
        .iter()
        .filter_map(|property| property.auto_var)
        .map(|id| string(file, id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|name| !name.starts_with("::"))
        .map(str::to_ascii_lowercase)
        .collect::<HashSet<_>>();
    for variable in &object.variables {
        let variable_name = string(file, variable.name)?;
        // Generated auto-property storage has no independent source API.
        if variable_name.starts_with("::")
            || (!backing.is_empty() && backing.contains(&variable_name.to_ascii_lowercase()))
        {
            continue;
        }
        members.push(Member {
            name: variable_name.into(),
            documentation: None,
            nullability: None,
            flags: Vec::new(),
            data: MemberData::Variable {
                ty: string(file, variable.type_name)?.into(),
                initial_literal: None,
            },
        });
    }
    for property in &object.properties {
        file.check_property_contract(property)
            .map_err(|err| error(&name, err.to_string()))?;
        members.push(Member {
            name: string(file, property.name)?.into(),
            documentation: documentation(file, property.documentation_string)?,
            nullability: None,
            flags: Vec::new(),
            data: MemberData::Property {
                ty: string(file, property.type_name)?.into(),
                access: if property.is_auto && property.is_readable && property.is_writable {
                    PropertyAccess::Auto
                } else if property.is_auto && property.is_readable && !property.is_writable {
                    PropertyAccess::AutoReadOnly
                } else {
                    PropertyAccess::Manual {
                        readable: property.is_readable,
                        writable: property.is_writable,
                    }
                },
                initial_literal: None,
            },
        });
    }
    for state in &object.states {
        let state_name = string(file, state.name)?;
        let functions = state
            .functions
            .iter()
            .map(|function| callable(file, function))
            .collect::<Result<Vec<_>, _>>()?;
        if state_name.is_empty() {
            members.extend(functions);
        } else {
            states.push(State {
                name: state_name.into(),
                documentation: None,
                auto: state_name.eq_ignore_ascii_case(auto_state),
                members: functions,
            });
        }
    }
    Ok(Script {
        name,
        documentation: documentation(file, object.documentation_string)?,
        parent: (!parent.is_empty()).then(|| parent.into()),
        is_native: false,
        flags: Vec::new(),
        imports: Vec::new(),
        members,
        states,
        source: None,
    })
}

fn string(file: &PexFile, id: folio_format_pex::PexStringId) -> Result<&str, GenerationError> {
    file.resolve_string(id).ok_or_else(|| {
        error(
            "PEX declaration",
            format!("unresolved string ID {}", id.index()),
        )
    })
}

fn callable(file: &PexFile, function: &PexFunction) -> Result<Member, GenerationError> {
    let return_type = string(file, function.return_type_name)?;
    Ok(Member {
        name: string(file, function.name)?.into(),
        documentation: documentation(file, function.documentation_string)?,
        nullability: None,
        flags: Vec::new(),
        data: MemberData::UnknownCallable {
            return_type: (!return_type.eq_ignore_ascii_case("none")).then(|| return_type.into()),
            global: function.is_global,
            native: function.is_native,
            parameters: function
                .parameters
                .iter()
                .enumerate()
                .map(|(index, parameter)| {
                    Ok(Parameter {
                        name: folio_profiles::TargetAbi::SkyrimSe
                            .parameter_name(index, string(file, parameter.name)?)
                            .into(),
                        ty: string(file, parameter.type_name)?.into(),
                        default: ParameterDefault::Unknown,
                    })
                })
                .collect::<Result<Vec<_>, GenerationError>>()?,
        },
    })
}

fn documentation(
    file: &PexFile,
    id: folio_format_pex::PexStringId,
) -> Result<Option<String>, GenerationError> {
    let text = string(file, id)?.trim();
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

#[cfg(test)]
mod tests;
