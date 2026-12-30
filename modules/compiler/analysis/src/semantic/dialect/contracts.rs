//! Inheritance, engine event contracts and state dispatch have separate rules.
use super::{Access, Entry, Facts, MemberInfo, MemberKind, MemberNamespace, Part, World, ast, key};

impl World {
    /// Private names and declarations in other runtime namespaces cannot
    /// hide an ancestor contract, even if ordinary source lookup stops there.
    pub(super) fn inherited_contract(
        &self,
        owner: &str,
        name: &str,
        namespace: MemberNamespace,
    ) -> Option<Entry> {
        let parent = self.exact_script(owner)?.parent.as_deref()?;
        let folded = key(name);
        for script in super::super::world::lineage(self, parent) {
            if let Some(unit) = self.folio.units.get(&script.name) {
                if let Some(entry) = unit.names.members.get(name)
                    && entry.access != Access::Private
                    && entry.info.kind.namespace() == namespace
                {
                    return Some(entry.clone());
                }
            } else if let Some(info) = script.members.in_namespace(namespace).get(&folded)
                && info.name == name
            {
                return Some(Entry::papyrus(script, info));
            }
        }
        None
    }
}

fn same_signature(left: &MemberInfo, right: &MemberInfo) -> bool {
    left.kind == right.kind
        && left.global == right.global
        && left.ty.same_type(&right.ty)
        && left.parameters.len() == right.parameters.len()
        && left
            .parameters
            .iter()
            .zip(&right.parameters)
            .all(|((_, a, _), (_, b, _))| a.same_type(b))
}

/// These engine types in the Skyrim SDK declare callbacks rather than user
/// implementations. The actual event names and argument shapes come from the
/// selected declarations. Untagged PEX functions cannot supply this evidence.
fn engine_declaration(base: &Entry) -> bool {
    base.info.kind == MemberKind::Event
        && base.info.definition.is_none()
        && matches!(
            base.owner(),
            "Form"
                | "ActiveMagicEffect"
                | "Alias"
                | "ReferenceAlias"
                | "LocationAlias"
                | "ObjectReference"
                | "Actor"
                | "Quest"
                | "TopicInfo"
                | "Scene"
        )
}

fn lifecycle(info: &MemberInfo) -> bool {
    matches!(info.name.as_str(), "OnInit" | "OnBeginState" | "OnEndState")
}

pub(super) fn callable(
    world: &World,
    part: Part<'_>,
    member: &ast::Member,
    state: Option<&str>,
    info: &MemberInfo,
    facts: &mut Facts,
) -> (Access, Option<Entry>) {
    let at = part.at(&member.name);
    let explicit = Access::explicit(&member.modifiers);
    let overriding = member.modifiers.has("override");
    let owner = part.name();
    let name = info.name.as_str();
    let event = info.kind == MemberKind::Event;
    let access = explicit.unwrap_or(Access::Private);
    let inherited = world.inherited_contract(owner, name, MemberNamespace::Callable);
    let local = world.folio.units[owner]
        .names
        .members
        .get(name)
        .filter(|item| item.callable());
    let lifecycle = lifecycle(info);
    if lifecycle && (!event || !info.parameters.is_empty() || info.global) {
        facts.error(
            at,
            "folio.event-signature",
            format!("{name} must be an instance event with no parameters"),
        );
    }
    if let Some(state) = state {
        let declaration = local.cloned().or(inherited);
        if explicit.is_some() || overriding || info.global || info.native {
            facts.error(at,"folio.state-modifier","a state implementation inherits the empty-state declaration and takes no visibility or override modifier");
        }
        if let Some(base) = declaration {
            check_base(info, &base, at, facts);
            return (base.access, Some(base));
        }
        if !matches!(name, "OnBeginState" | "OnEndState") {
            facts.error(
                at,
                "folio.state-contract",
                format!("{state}.{name} needs a matching empty-state declaration"),
            );
        }
        return (Access::Export, None);
    }
    if let Some(base) = inherited {
        check_override(&member.modifiers, info, &base, at, facts);
        return (base.access, Some(base));
    }
    if overriding {
        facts.error(
            at,
            "folio.no-override",
            format!("no inherited declaration matches {name}"),
        );
    }
    if event && lifecycle {
        if explicit.is_some() {
            facts.error(
                at,
                "folio.engine-event",
                "engine events use event without a visibility modifier",
            );
        }
        return (Access::Export, None);
    }
    if event && access != Access::Export {
        facts.error(
            at,
            "folio.unknown-event",
            format!("no known event {name}; a new event entry requires export event"),
        );
    }
    (if event { Access::Export } else { access }, None)
}

fn check_override(
    modifiers: &ast::Modifiers,
    info: &MemberInfo,
    base: &Entry,
    at: super::SourceSpan,
    facts: &mut Facts,
) {
    let explicit = Access::explicit(modifiers);
    let overriding = modifiers.has("override");
    let name = &info.name;
    if engine_declaration(base) {
        if overriding || explicit.is_some() {
            facts.error(
                at,
                "folio.engine-event",
                "respond to an engine event with event and no visibility modifier",
            );
        }
    } else if !overriding {
        facts.conflict(
            at,
            "folio.override-required",
            format!("use override to implement inherited {name}"),
            base.info.definition,
        );
    }
    if overriding && explicit.is_some() {
        facts.error(
            at,
            "folio.override-access",
            "override inherits visibility and cannot repeat it",
        );
    }
    if info.global || base.info.global {
        facts.error(
            at,
            "folio.global-override",
            "a global function cannot be overridden",
        );
    }
    check_base(info, base, at, facts);
}

fn check_base(info: &MemberInfo, base: &Entry, at: super::SourceSpan, facts: &mut Facts) {
    if base.info.kind == MemberKind::UnknownCallable {
        // The shared ancestor pass reports this for unclassified binary members.
        return;
    }
    if !same_signature(info, &base.info) {
        facts.conflict(
            at,
            "folio.signature-mismatch",
            format!(
                "{} does not match the inherited or state declaration",
                info.name
            ),
            base.info.definition,
        );
    }
}
