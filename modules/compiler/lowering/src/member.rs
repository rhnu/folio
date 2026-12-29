//! Legalize only the selected body. Existing fields are external storage,
//! including the exact names of Auto property backing fields.
use std::collections::HashSet;

use folio_skyrim_ir::ValidatedMember;

use super::{
    Diagnostic, ExternalSlot, FunctionLowerer, LoweringError, MemberKind, Severity, TargetProfile,
    Type, UserFlag, flag_definitions, function::Layout, mir_diagnostic, reject, script_header,
    target_type, validate_function_shapes,
};

/// Physical names and types supplied by the host, in their original order.
#[derive(Default)]
pub struct MemberStorage {
    pub fields: Vec<(String, Type)>,
    pub auto_fields: Vec<(String, usize)>,
    pub parameters: Vec<String>,
}

fn diagnostics(error: LoweringError) -> Vec<Diagnostic> {
    match error {
        LoweringError::Rejected(issues) => issues,
        LoweringError::Cancelled => unreachable!("isolated member lowering cannot be cancelled"),
    }
}

/// Preserve the original frame parameter names, even where the editable PSC
/// uses legal aliases for compiler-specific or numeric identifiers.
///
/// # Errors
/// Returns diagnostics for ambiguous bodies, invalid storage or target constraints.
pub fn lower_member(
    source: &folio_hir::Script,
    storage: MemberStorage,
    target: TargetProfile,
    user_flags: &[UserFlag],
) -> Result<ValidatedMember, Vec<Diagnostic>> {
    let [body] = source.bodies.as_slice() else {
        return Err(vec![Diagnostic::new(
            "lowering.member",
            Severity::Error,
            "expected exactly one replacement body",
        )]);
    };
    let flags = flag_definitions(target, user_flags);
    let mut issues = Vec::new();
    let mut owner = script_header(source, target, &flags, &mut issues).map_err(diagnostics)?;
    let Some(member) = source.members.get(body.member.0) else {
        return Err(vec![reject(
            "lowering.member",
            "replacement declaration is missing",
            owner.source,
        )]);
    };
    if !target.accepts(source.dialect)
        || !matches!(member.kind, MemberKind::Function { native: false, .. })
        || storage.parameters.len() != member.parameters.len()
    {
        return Err(vec![reject(
            "lowering.member",
            "incompatible replacement signature or target",
            member.span,
        )]);
    }
    validate_function_shapes(source, &mut issues);
    let mut slots = Vec::with_capacity(storage.fields.len() + owner.external_slots.len());
    for (name, ty) in storage.fields {
        let Some(ty) = target_type(&ty) else {
            return Err(vec![reject(
                "lowering.member-field",
                format!("invalid host field type for {name}"),
                member.span,
            )]);
        };
        slots.push(ExternalSlot {
            owner: owner.name.clone(),
            name,
            ty,
        });
    }
    let count = slots.len();
    slots.append(&mut owner.external_slots);
    owner.external_slots = slots;
    let mut layout = Layout::new(source, &owner, &|| false);
    for (property, field) in storage.auto_fields {
        if field >= count {
            return Err(vec![reject(
                "lowering.member-field",
                format!("missing backing field for {property}"),
                member.span,
            )]);
        }
        layout.bind_existing_auto(&owner.name, &property, field);
    }
    if !issues.is_empty() {
        return Err(issues);
    }
    let graph = folio_mir::build_body(source, body, &|| false).map_err(diagnostics)?;
    let mut lowerer = FunctionLowerer::new(&layout, member, &graph, target, &flags)
        .map_err(|issue| vec![issue])?;
    lowerer.lower().map_err(diagnostics)?;
    let (function, errors, decisions) = lowerer.finish();
    let Some(mut function) = function else {
        return Err(errors);
    };
    owner.decisions.extend(decisions);
    for (parameter, name) in function.parameters.iter_mut().zip(storage.parameters) {
        parameter.name = name;
    }
    // External compilers may also use Folio's reserved names. Skyrim IR uses ordinal
    // slots throughout, so allocating fresh VM names here is safe for all uses.
    let mut occupied: HashSet<_> = owner
        .external_slots
        .iter()
        .map(|slot| &slot.name)
        .chain(function.parameters.iter().map(|slot| &slot.name))
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut next = 0;
    for local in &mut function.locals {
        if !occupied.insert(local.name.to_ascii_lowercase()) {
            loop {
                local.name = format!("::folio_local{next}");
                next += 1;
                if occupied.insert(local.name.clone()) {
                    break;
                }
            }
        }
    }
    ValidatedMember::new(owner, function)
        .map_err(|errors| errors.iter().map(mir_diagnostic).collect())
}
