//! Compile a selected Papyrus body in the project environment without building,
//! deploying or replacing the surrounding script.
use std::collections::{HashMap, HashSet};

use folio_diagnostics::{Diagnostic, Severity};
use folio_format_declarations::Script;
use folio_format_pex::{PexFile, PexFunction, PexMemberId, PexMemberKind, PexObject, PexStringId};
use folio_hir::{MemberKind, Type};
use folio_lowering::MemberStorage;
use folio_papyrus::PapyrusDialect;
use folio_project_resolve::ResolvedProject;
use folio_source::FileId;

use crate::ProjectAnalysis;

mod source;

const PATCH_FILE: FileId = FileId(u32::MAX);

/// Original PEX with a replacement frame and instructions. Publication and
/// input freshness checks are separate from this in-memory operation.
#[derive(Debug)]
pub struct Patched {
    pub file: PexFile,
    pub diagnostics: Vec<Diagnostic>,
}

type Result<T> = std::result::Result<T, Vec<Diagnostic>>;

/// Compile one script member, using the original PEX as the authority on local
/// declarations and existing storage. Source may contain the member alone or
/// the surrounding script. Diagnostic byte ranges refer to the supplied source.
///
/// # Errors
/// Returns diagnostics if the target or debug association is ambiguous, the
/// source is incompatible, or code generation cannot preserve the host layout.
#[tracing::instrument(skip_all, fields(phase = "pex.patch", member = ?id))]
pub fn replace_member(
    project: &ResolvedProject,
    original: &PexFile,
    id: PexMemberId,
    source: &str,
) -> Result<Patched> {
    let context = project.context();
    if !original.is_complete()
        || original.target() != folio_backend_pex::format_for(context.target.abi)
    {
        return Err(error(
            "pex.patch-target",
            "incomplete PEX or incompatible project target",
        ));
    }
    let target = Target::lookup(original, id, context.dialect)?;
    let owner = folio_declaration_tools::project_pex_object(original, target.object)
        .map_err(|cause| error("pex.patch-host", cause.to_string()))?;
    check_unique(&owner)?;
    let fragment = source::select(&target, source)?;
    let snapshot = ProjectAnalysis::new()
        .sync_project(project)
        .map_err(|cause| error("pex.patch-project", cause.to_string()))?;
    let (script, mut diagnostics) = snapshot
        .view()
        .analysis
        .analyze_member(
            &owner,
            context.dialect,
            PATCH_FILE,
            std::sync::Arc::clone(&fragment.text),
        )
        .map_err(|issues| fragment.remap(issues))?;
    diagnostics = fragment.remap(diagnostics);
    target.check_signature(&script)?;
    let lowered = folio_lowering::lower_member(
        &script,
        target.storage()?,
        context.target,
        &context.user_flags,
    )
    .map_err(|issues| fragment.remap(issues))?;
    let mut file = folio_backend_pex::emit_member(original, id, &lowered)
        .map_err(|issue| fragment.remap(vec![issue]))?;
    target.update_debug(&mut file, &mut diagnostics)?;
    tracing::info!(
        script = target.script,
        added_strings = file.string_table().len() - original.string_table().len(),
        "compiled replacement member"
    );
    Ok(Patched { file, diagnostics })
}

fn error(code: &'static str, message: impl Into<String>) -> Vec<Diagnostic> {
    vec![Diagnostic::new(code, Severity::Error, message)]
}

fn text(file: &PexFile, id: PexStringId) -> Result<&str> {
    file.resolve_string(id).ok_or_else(|| {
        error(
            "pex.patch-string",
            format!("invalid PEX string ID {}", id.index()),
        )
    })
}

/// Never let a map insertion select one of two declarations implicitly.
fn check_unique(owner: &Script) -> Result<()> {
    let mut states = HashSet::new();
    for state in &owner.states {
        if !states.insert(state.name.to_ascii_lowercase()) {
            return Err(error(
                "pex.patch-ambiguous",
                format!("duplicate state {}", state.name),
            ));
        }
    }
    for members in
        std::iter::once(&owner.members).chain(owner.states.iter().map(|state| &state.members))
    {
        let mut names = HashSet::new();
        for member in members {
            let key = (member.kind().namespace(), member.name.to_ascii_lowercase());
            if !names.insert(key) {
                return Err(error(
                    "pex.patch-ambiguous",
                    format!("duplicate declaration for {}", member.name),
                ));
            }
        }
    }
    Ok(())
}

struct Target<'a> {
    file: &'a PexFile,
    id: PexMemberId,
    dialect: PapyrusDialect,
    object: &'a PexObject,
    function: &'a PexFunction,
    script: &'a str,
    parent: &'a str,
    state: &'a str,
    property: Option<(&'a str, &'a str)>,
    name: &'a str,
}

impl<'a> Target<'a> {
    fn lookup(file: &'a PexFile, id: PexMemberId, dialect: PapyrusDialect) -> Result<Self> {
        let function = file
            .function(id)
            .ok_or_else(|| error("pex.patch-target", "selected PEX member does not exist"))?;
        if function.is_native {
            return Err(error(
                "pex.patch-native",
                "a native declaration has no replaceable Papyrus body",
            ));
        }
        let object = &file.objects[id.object];
        let script = text(file, object.name)?;
        if file
            .objects
            .iter()
            .filter(|item| {
                file.resolve_string(item.name)
                    .is_some_and(|name| name.eq_ignore_ascii_case(script))
            })
            .count()
            != 1
        {
            return Err(error(
                "pex.patch-ambiguous",
                format!("multiple PEX objects named {script}"),
            ));
        }
        let parent = text(file, object.parent_class_name)?;
        let (state, property, name) = match id.kind {
            PexMemberKind::State { state, .. } => (
                text(file, object.states[state].name)?,
                None,
                text(file, function.name)?,
            ),
            PexMemberKind::Getter { property } | PexMemberKind::Setter { property } => {
                let prop = &object.properties[property];
                let ty = text(file, prop.type_name)?;
                if dialect.type_shape(ty).is_none() {
                    return Err(error(
                        "pex.patch-type",
                        format!("invalid property type {ty:?}"),
                    ));
                }
                let name = if matches!(id.kind, PexMemberKind::Getter { .. }) {
                    "Get"
                } else {
                    "Set"
                };
                ("", Some((text(file, prop.name)?, ty)), name)
            },
        };
        for value in [
            Some(script),
            (!parent.is_empty()).then_some(parent),
            (!state.is_empty()).then_some(state),
            property.map(|(name, _)| name),
            Some(name),
        ]
        .into_iter()
        .flatten()
        {
            if !dialect.is_identifier(value) {
                return Err(error(
                    "pex.patch-name",
                    format!("cannot address PEX name {value:?} from source"),
                ));
            }
        }
        Ok(Self {
            file,
            id,
            dialect,
            object,
            function,
            script,
            parent,
            state,
            property,
            name,
        })
    }

    fn check_signature(&self, script: &folio_hir::Script) -> Result<()> {
        let Some(member) = script
            .members
            .iter()
            .find(|member| matches!(member.kind, MemberKind::Function { .. }))
        else {
            return Err(error(
                "pex.patch-source",
                "replacement has no callable declaration",
            ));
        };
        let original = self.function;
        let return_type = text(self.file, original.return_type_name)?;
        let expected = if return_type.eq_ignore_ascii_case("none") {
            Type::Void
        } else {
            Type::from_spelling(return_type, self.dialect)
        };
        if !matches!(member.kind, MemberKind::Function { global, native:false, .. } if global == original.is_global)
            || !member.ty.same_type(&expected)
            || member.parameters.len() != original.parameters.len()
        {
            return Err(error(
                "pex.patch-signature",
                format!(
                    "{} must retain its return type ({return_type}), {} parameters, global status and non-native implementation",
                    self.name,
                    original.parameters.len()
                ),
            ));
        }
        for (index, (actual, stored)) in member
            .parameters
            .iter()
            .zip(&original.parameters)
            .enumerate()
        {
            let ty = text(self.file, stored.type_name)?;
            if !actual.ty.same_type(&Type::from_spelling(ty, self.dialect)) {
                return Err(error(
                    "pex.patch-signature",
                    format!(
                        "{} parameter {} must retain type {ty}",
                        self.name,
                        index + 1
                    ),
                ));
            }
        }
        Ok(())
    }

    fn storage(&self) -> Result<MemberStorage> {
        let mut storage = MemberStorage::default();
        let mut indices = HashMap::new();
        for (index, variable) in self.object.variables.iter().enumerate() {
            let name = text(self.file, variable.name)?;
            let ty = Type::from_spelling(text(self.file, variable.type_name)?, self.dialect);
            if indices.insert(name.to_ascii_lowercase(), index).is_some() {
                return Err(error(
                    "pex.patch-ambiguous",
                    format!("multiple storage slots named {name}"),
                ));
            }
            storage.fields.push((name.to_owned(), ty));
        }
        for property in &self.object.properties {
            if let Some(slot) = property.auto_var {
                let name = text(self.file, property.name)?;
                let field = text(self.file, slot)?;
                let ty = Type::from_spelling(text(self.file, property.type_name)?, self.dialect);
                let Some(&index) = indices
                    .get(&field.to_ascii_lowercase())
                    .filter(|&&index| storage.fields[index].1.same_type(&ty))
                else {
                    return Err(error(
                        "pex.patch-storage",
                        format!(
                            "property {name} does not resolve to a compatible backing field {field}"
                        ),
                    ));
                };
                storage.auto_fields.push((name.into(), index));
            }
        }
        for parameter in &self.function.parameters {
            storage
                .parameters
                .push(text(self.file, parameter.name)?.to_owned());
        }
        Ok(storage)
    }

    /// A fragment has no verified mapping to the source file named by this PEX.
    /// Never borrow a same-named method's mapping from another state.
    fn update_debug(&self, file: &mut PexFile, diagnostics: &mut Vec<Diagnostic>) -> Result<()> {
        let Some(debug) = &mut file.debug_info else {
            return Ok(());
        };
        let name = self.property.map_or(self.name, |(property, _)| property);
        let mut selected = None;
        let mut ambiguous_empty = false;
        for (index, entry) in debug.functions.iter().enumerate() {
            if entry.function_type != self.id.kind.debug_type()
                || !text(self.file, entry.object_name)?.eq_ignore_ascii_case(self.script)
                || !text(self.file, entry.function_name)?.eq_ignore_ascii_case(name)
            {
                continue;
            }
            let state = text(self.file, entry.state_name)?;
            if state.eq_ignore_ascii_case(self.state) {
                if selected.replace(index).is_some() {
                    return Err(error(
                        "pex.patch-debug",
                        format!(
                            "multiple debug records describe {} in state {:?}",
                            name, self.state
                        ),
                    ));
                }
            } else if state.is_empty() && !entry.instruction_line_map.is_empty() {
                ambiguous_empty = true;
            }
        }
        if let Some(index) = selected {
            let lines = &mut debug.functions[index].instruction_line_map;
            if !lines.is_empty() {
                lines.clear();
                diagnostics.push(Diagnostic::new("pex.patch-debug-cleared", Severity::Warning,
                    format!("cleared the obsolete line map for {name} in state {:?}; the replacement has no verified original source lines", self.state)));
            }
        } else if ambiguous_empty {
            diagnostics.push(Diagnostic::new("pex.patch-debug-unresolved", Severity::Warning,
                format!("no line map specifically names state {:?}; a same-named empty-state record was preserved", self.state)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
