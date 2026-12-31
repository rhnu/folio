//! Dependency sites and declaration resolution without a guessed load order.
use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
};

use folio_format_declarations::{
    Member, MemberData, MemberKind, MemberNamespace, PropertyAccess, Script,
};
use folio_profiles::{PapyrusDialect, TargetAbi};

use super::{Call, Frame, Hit, Op, PexInstruction, Query, Value, destination, text};

#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    pub source: &'a str,
    pub script: &'a Script,
}

/// Reusable name index borrowing the entire batch's declaration sources.
pub struct DependencyIndex<'a> {
    provided: bool,
    scripts: HashMap<String, Vec<Provider<'a>>>,
}

/// The catalog can contain thousands of SDK scripts. Index the members only
/// when a lookup reaches an unambiguous provider, then share it across inputs.
struct Provider<'a> {
    candidate: Candidate<'a>,
    members: OnceLock<HashMap<String, Vec<&'a Member>>>,
}

fn callable(member: &Member) -> bool { member.kind().namespace() == MemberNamespace::Callable }

impl<'a> Provider<'a> {
    fn named(&self, key: &str) -> &[&'a Member] {
        let members = self.members.get_or_init(|| {
            let script = self.candidate.script;
            let states = script
                .states
                .iter()
                .flat_map(|s| &s.members)
                .filter(|m| callable(m));
            let mut index = HashMap::<String, Vec<_>>::new();
            for member in script.members.iter().chain(states) {
                index
                    .entry(member.name.to_ascii_lowercase())
                    .or_default()
                    .push(member);
            }
            index
        });
        members.get(key).map_or(&[], Vec::as_slice)
    }
}

/// A selection restricts call sites, never the declarations they can use.
#[derive(Default)]
pub(super) struct ObjectMembers {
    functions: HashMap<String, Vec<(usize, usize)>>,
    properties: HashSet<String>,
}

enum Compatibility {
    Compatible,
    Incompatible,
    Unknown,
}

impl Query<'_> {
    /// No supplied declarations is distinct from an explicit empty set.
    /// Script names and candidate locations are retained for ambiguous results.
    pub fn deps(&self, index: &DependencyIndex<'_>) -> Vec<Hit> {
        let file = &self.inspection.file;
        let mut hits = Vec::new();
        for (_, object) in self.objects() {
            if !object.parent.is_empty() {
                let mut hit = Hit::named("parent", object.parent).in_object(object.name);
                index.resolve(object.parent, &mut hit);
                hits.push(hit);
            }
            if self.selected.is_none() {
                for (name, ty) in object
                    .body
                    .variables
                    .iter()
                    .map(|v| (v.name, v.type_name))
                    .chain(object.body.properties.iter().map(|p| (p.name, p.type_name)))
                {
                    let ty = text(file, ty);
                    if let Some(script) = script_type(ty, object.name) {
                        let mut hit = Hit::named("type", script)
                            .in_object(object.name)
                            .with_detail(format!("{}: {ty}", text(file, name)));
                        index.resolve(script, &mut hit);
                        hits.push(hit);
                    }
                }
            }
        }
        for frame in self.frames() {
            frame.dependencies(index, &mut hits);
        }
        hits
    }
}

pub(super) fn primitive(name: &str) -> bool {
    ["None", "Int", "Bool", "Float", "String"]
        .iter()
        .any(|item| name.eq_ignore_ascii_case(item))
}

fn script_type<'a>(ty: &'a str, owner: &str) -> Option<&'a str> {
    let name = ty.strip_suffix("[]").unwrap_or(ty);
    (!name.is_empty() && !primitive(name) && !name.eq_ignore_ascii_case(owner)).then_some(name)
}

impl Frame<'_> {
    fn object_members(&self) -> &ObjectMembers {
        self.object.members.get_or_init(|| {
            let mut members = ObjectMembers::default();
            for (state_id, state) in self.object.body.states.iter().enumerate() {
                for (index, function) in state.functions.iter().enumerate() {
                    members
                        .functions
                        .entry(text(self.file, function.name).to_ascii_lowercase())
                        .or_default()
                        .push((state_id, index));
                }
            }
            members.properties.extend(
                self.object
                    .body
                    .properties
                    .iter()
                    .map(|property| text(self.file, property.name).to_ascii_lowercase()),
            );
            members
        })
    }

    fn dependencies(&self, index: &DependencyIndex<'_>, hits: &mut Vec<Hit>) {
        let function = self.function;
        let types = std::iter::once(("return", function.return_type_name))
            .chain(
                function
                    .parameters
                    .iter()
                    .map(|p| (text(self.file, p.name), p.type_name)),
            )
            .chain(
                function
                    .locals
                    .iter()
                    .map(|l| (text(self.file, l.name), l.type_name)),
            );
        for (name, ty) in types {
            let ty = text(self.file, ty);
            if let Some(script) = script_type(ty, self.object.name) {
                let mut hit = self
                    .hit("type", script, None)
                    .with_detail(format!("{name}: {ty}"));
                index.resolve(script, &mut hit);
                hits.push(hit);
            }
        }
        for (pc, inst) in function.instructions.iter().enumerate() {
            let Some(mut call) = self.call(inst) else {
                continue;
            };
            let mut inferred = None;
            if inst.opcode == Op::CallMethod
                && call.owner.is_none()
                && let Some(&receiver) = inst.arguments.get(1)
                && let Some((owner, member)) = index.inherited_storage(self, receiver)
            {
                call.owner = member.ty();
                inferred = Some((owner, member));
            }
            let Some(mut hit) = self.call_dependency(index, pc, inst, call) else {
                continue;
            };
            if let Some((owner, member)) = inferred {
                hit.evidence = Some("inferred");
                let kind = if member.kind() == MemberKind::Property {
                    "Auto property"
                } else {
                    "field"
                };
                let origin = format!("receiver from inherited {kind} {owner}.{}", member.name);
                hit.detail = Some(match hit.detail {
                    Some(reason) => format!("{origin}, {reason}"),
                    None => origin,
                });
            }
            hits.push(hit);
        }
    }

    /// Successful local and implicit calls need no dependency entry. All
    /// reported calls share the receiver evidence collected by the caller.
    fn call_dependency<'f>(
        &'f self,
        index: &DependencyIndex<'_>,
        pc: usize,
        inst: &PexInstruction,
        mut call: Call<'f>,
    ) -> Option<Hit> {
        let issue = |(status, reason): (&'static str, String)| {
            let mut hit = self
                .hit("call", call.qualified(), Some(pc))
                .with_detail(reason);
            hit.status = Some(status);
            hit
        };
        // GotoState dispatches optional callbacks on Self even if the
        // empty state, all named states and the SDK omit the declaration.
        if inst.opcode == Op::CallMethod
            && let Some(signature) = implicit_signature(call.name)
        {
            return index
                .implicit_issue(self, inst, &call, signature)
                .map(issue);
        }
        if inst.opcode != Op::CallParent
            && call
                .owner
                .is_some_and(|name| name.eq_ignore_ascii_case(self.object.name))
        {
            // The inspected object is authoritative even without an SDK.
            if let Some(targets) = self
                .object_members()
                .functions
                .get(&call.name.to_ascii_lowercase())
            {
                let signatures = targets.iter().map(|&(state, item)| {
                    let target = &self.object.body.states[state].functions[item];
                    (
                        target.is_global,
                        target
                            .parameters
                            .iter()
                            .map(|p| text(self.file, p.type_name)),
                        text(self.file, target.return_type_name),
                    )
                });
                return index.signature_issue(self, inst, signatures).map(issue);
            }
            if self.object.parent.is_empty() {
                return Some(issue((
                    "missing",
                    "no matching declaration or parent".into(),
                )));
            }
            call.owner = Some(self.object.parent);
        }
        let mut hit = self.hit("call", call.qualified(), Some(pc));
        index.resolve_call(self, inst, &call, &mut hit);
        Some(hit)
    }
}

fn implicit_signature(name: &str) -> Option<(&'static [&'static str], &'static str)> {
    let [get, goto] = TargetAbi::SkyrimSe.state_methods();
    if name.eq_ignore_ascii_case(get) {
        Some((&[], "String"))
    } else if name.eq_ignore_ascii_case(goto) {
        Some((&["String"], "None"))
    } else if PapyrusDialect::Skyrim.is_state_callback(name) {
        Some((&[], "None"))
    } else {
        None
    }
}

impl<'a> DependencyIndex<'a> {
    pub fn new(declarations: Option<&[Candidate<'a>]>) -> Self {
        let mut index = Self {
            provided: declarations.is_some(),
            scripts: HashMap::new(),
        };
        for &candidate in declarations.unwrap_or_default() {
            index
                .scripts
                .entry(candidate.script.name.to_ascii_lowercase())
                .or_default()
                .push(Provider {
                    candidate,
                    members: OnceLock::new(),
                });
        }
        for matches in index.scripts.values_mut() {
            matches.sort_by_key(|provider| provider.candidate.source);
        }
        index
    }

    /// Only a unique ancestor with the correct storage kind can supply a type
    /// for a slot absent from the current frame and object.
    fn inherited_storage(&self, frame: &Frame<'_>, value: Value) -> Option<(&'a str, &'a Member)> {
        if frame.function.is_global || frame.object.parent.is_empty() {
            return None;
        }
        let raw = frame.ident(value)?;
        let (name, kind) = if let Some(name) = TargetAbi::SkyrimSe.auto_property_name(raw) {
            if frame
                .object_members()
                .properties
                .contains(&name.to_ascii_lowercase())
            {
                return None;
            }
            (name, MemberKind::Property)
        } else if PapyrusDialect::Skyrim.is_identifier(raw) {
            (raw, MemberKind::Variable)
        } else {
            return None;
        };
        let mut parent = frame.object.parent;
        let key = name.to_ascii_lowercase();
        let mut seen = HashSet::from([frame.object.name.to_ascii_lowercase()]);
        while seen.insert(parent.to_ascii_lowercase()) {
            let [provider] = self.scripts.get(&parent.to_ascii_lowercase())?.as_slice() else {
                return None;
            };
            let script = provider.candidate.script;
            let mut matches = provider
                .named(&key)
                .iter()
                .copied()
                .filter(|m| m.kind() == kind);
            if let Some(member) = matches.next() {
                return (matches.next().is_none()
                    && matches!(
                        &member.data,
                        MemberData::Variable { .. }
                            | MemberData::Property {
                                access: PropertyAccess::Auto,
                                ..
                            }
                    ))
                .then_some((&script.name, member));
            }
            parent = script.parent.as_deref()?;
        }
        None
    }

    fn operand_type<'f>(&self, frame: &Frame<'f>, value: Value) -> Option<&'f str>
    where
        'a: 'f,
    {
        frame
            .ty(value)
            .or_else(|| self.inherited_storage(frame, value)?.1.ty())
    }

    fn resolve(&self, name: &str, hit: &mut Hit) -> Option<&Provider<'a>> {
        if !self.provided {
            hit.status = Some("unprovided");
            return None;
        }
        let matches = self
            .scripts
            .get(&name.to_ascii_lowercase())
            .map_or(&[][..], Vec::as_slice);
        hit.candidates = matches
            .iter()
            .map(|provider| provider.candidate.source.to_owned())
            .collect();
        match matches {
            [one] => {
                hit.status = Some("resolved");
                Some(one)
            },
            [] => {
                hit.status = Some("missing");
                None
            },
            _ => {
                hit.status = Some("ambiguous");
                None
            },
        }
    }

    fn resolve_call(
        &self,
        frame: &Frame<'_>,
        inst: &PexInstruction,
        call: &Call<'_>,
        hit: &mut Hit,
    ) {
        let Some(mut name) = call.owner else {
            hit.status = Some("unknown");
            hit.detail = Some("receiver type is unknown".to_owned());
            return;
        };
        let mut visited = HashSet::new();
        let key = call.name.to_ascii_lowercase();
        loop {
            if !visited.insert(name.to_ascii_lowercase()) {
                hit.status = Some("unknown");
                hit.detail = Some(format!("inheritance cycle at {name}"));
                return;
            }
            let Some(provider) = self.resolve(name, hit) else {
                if visited.len() > 1 {
                    hit.detail = Some(format!("while looking in ancestor {name}"));
                }
                return;
            };
            let mut declarations = provider
                .named(&key)
                .iter()
                .copied()
                .filter(|member| callable(member))
                .peekable();
            if declarations.peek().is_some() {
                let signatures = declarations.map(|member| {
                    (
                        member.is_global(),
                        member.parameters().iter().map(|p| p.ty.as_str()),
                        member.ty().unwrap_or("None"),
                    )
                });
                if let Some((status, reason)) = self.signature_issue(frame, inst, signatures) {
                    hit.status = Some(status);
                    hit.detail = Some(reason);
                } else if visited.len() > 1 {
                    hit.detail = Some(format!("inherited from {name}"));
                }
                return;
            }
            let Some(parent) = provider.candidate.script.parent.as_deref() else {
                hit.status = Some("missing");
                hit.detail = Some(format!(
                    "no declaration of {} on the receiver or its ancestors",
                    call.name
                ));
                return;
            };
            name = parent;
        }
    }

    fn implicit_issue(
        &self,
        frame: &Frame<'_>,
        inst: &PexInstruction,
        call: &Call<'_>,
        (parameters, result): (&[&str], &str),
    ) -> Option<(&'static str, String)> {
        let mut unknown = None;
        if let Some(reason) = self.operand_mismatch(
            frame,
            inst,
            parameters.iter().copied(),
            result,
            &mut unknown,
        ) {
            return Some(("signature-mismatch", reason));
        }
        match call.owner {
            Some(ty) if primitive(ty) || ty.ends_with("[]") => Some((
                "signature-mismatch",
                format!("state dispatch requires a script, found {ty}"),
            )),
            None => Some(("unknown", "receiver type is unknown".into())),
            _ => unknown.map(|reason| ("unknown", reason)),
        }
    }

    /// Static and instance dispatch select separate tables. Check every
    /// matching state implementation, preferring proven errors to unknowns.
    fn signature_issue<'m, P: ExactSizeIterator<Item = &'m str>>(
        &self,
        frame: &Frame<'_>,
        inst: &PexInstruction,
        signatures: impl Iterator<Item = (bool, P, &'m str)>,
    ) -> Option<(&'static str, String)> {
        let mut matched = false;
        let mut unknown = None;
        for (global, parameters, result) in signatures {
            if global != (inst.opcode == Op::CallStatic) {
                continue;
            }
            matched = true;
            if let Some(reason) =
                self.operand_mismatch(frame, inst, parameters, result, &mut unknown)
            {
                return Some(("signature-mismatch", reason));
            }
        }
        if !matched {
            return Some((
                "signature-mismatch",
                "static and instance dispatch differ".into(),
            ));
        }
        unknown.map(|reason| ("unknown", reason))
    }

    fn operand_mismatch<'m>(
        &self,
        frame: &Frame<'_>,
        inst: &PexInstruction,
        parameters: impl ExactSizeIterator<Item = &'m str>,
        result: &str,
        unknown: &mut Option<String>,
    ) -> Option<String> {
        let args = &inst.variadic_arguments;
        if parameters.len() != args.len() {
            return Some(format!(
                "expected {} arguments, found {}",
                parameters.len(),
                args.len()
            ));
        }
        for (index, (parameter, value)) in parameters.zip(args).enumerate() {
            let Some(ty) = self.operand_type(frame, *value) else {
                unknown.get_or_insert_with(|| format!("unknown type for argument {}", index + 1));
                continue;
            };
            match self.compatibility(frame, ty, parameter, matches!(value, Value::None)) {
                Compatibility::Compatible => {},
                Compatibility::Incompatible => {
                    return Some(format!(
                        "argument {} expects {parameter}, found {ty}",
                        index + 1
                    ));
                },
                Compatibility::Unknown => {
                    unknown.get_or_insert_with(|| {
                        format!(
                            "cannot verify argument {} from {ty} to {parameter}",
                            index + 1
                        )
                    });
                },
            }
        }
        if let Some(dest) = destination(inst.opcode).and_then(|i| inst.arguments.get(i)) {
            let Some(expected) = self.operand_type(frame, *dest) else {
                if !frame
                    .ident(*dest)
                    .is_some_and(|name| name.eq_ignore_ascii_case("::NoneVar"))
                {
                    unknown.get_or_insert_with(|| "unknown return slot type".into());
                }
                return None;
            };
            if expected.eq_ignore_ascii_case("None") {
                return None;
            }
            match self.compatibility(frame, result, expected, false) {
                Compatibility::Compatible => {},
                Compatibility::Incompatible => {
                    return Some(format!(
                        "return slot expects {expected}, declaration returns {result}"
                    ));
                },
                Compatibility::Unknown => {
                    unknown.get_or_insert_with(|| {
                        format!("cannot verify return type {result} against {expected}")
                    });
                },
            }
        }
        None
    }

    fn compatibility(
        &self,
        frame: &Frame<'_>,
        actual: &str,
        expected: &str,
        null: bool,
    ) -> Compatibility {
        use Compatibility::{Compatible, Incompatible, Unknown};
        if actual.eq_ignore_ascii_case(expected) {
            return Compatible;
        }
        if null {
            return if primitive(expected) {
                Incompatible
            } else {
                Compatible
            };
        }
        if actual.eq_ignore_ascii_case("Int") && expected.eq_ignore_ascii_case("Float") {
            return Compatible;
        }
        if primitive(actual)
            || primitive(expected)
            || actual.ends_with("[]")
            || expected.ends_with("[]")
        {
            return Incompatible;
        }
        let mut current = actual;
        let mut seen = HashSet::new();
        while seen.insert(current.to_ascii_lowercase()) {
            // The object under inspection owns its ancestry even if the
            // external declaration set omits it or describes an older binary.
            let parent = if current.eq_ignore_ascii_case(frame.object.name) {
                (!frame.object.parent.is_empty()).then_some(frame.object.parent)
            } else if let Some([provider]) = self
                .scripts
                .get(&current.to_ascii_lowercase())
                .map(Vec::as_slice)
            {
                provider.candidate.script.parent.as_deref()
            } else {
                return Unknown;
            };
            let Some(parent) = parent else {
                return Incompatible;
            };
            if parent.eq_ignore_ascii_case(expected) {
                return Compatible;
            }
            current = parent;
        }
        Unknown
    }
}
