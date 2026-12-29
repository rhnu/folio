//! Match physical roles and resolved names before comparing frames and code.
use std::{collections::HashMap, fmt::Write};

use super::{
    Change, Declarations, MemberDecompiler, PexFunction, PexInstruction, PexMemberId,
    PexMemberKind, PexStringId, PexValue, Side, align, preview, record, same_value,
};

struct Member<'a> {
    id: PexMemberId,
    function: &'a PexFunction,
    offsets: &'a [usize],
    key: (u32, u32, u32, u8),
}

fn members<'a>(side: &Side<'a>) -> Vec<Member<'a>> {
    side.file
        .member_ids()
        .enumerate()
        .filter_map(|(ordinal, id)| {
            let object = &side.file.objects[id.object];
            let function = side.file.function(id)?;
            let (state, name) = match id.kind {
                PexMemberKind::State { state, .. } => {
                    (side.key(object.states[state].name), function.name)
                },
                PexMemberKind::Getter { property } | PexMemberKind::Setter { property } => {
                    (0, object.properties[property].name)
                },
            };
            Some(Member {
                id,
                function,
                offsets: side.offsets.get(ordinal).map_or(&[], Vec::as_slice),
                key: (
                    side.key(object.name),
                    state,
                    side.key(name),
                    id.kind.debug_type().as_byte(),
                ),
            })
        })
        .collect()
}

fn path(side: &Side<'_>, id: PexMemberId) -> String {
    let object = &side.file.objects[id.object];
    let owner = side.name(object.name);
    let member = match id.kind {
        PexMemberKind::State { state, function } => {
            let body = &object.states[state];
            let scope = side.name(body.name);
            let scope = if scope.is_empty() { "<default>" } else { scope };
            let name = side.name(body.functions[function].name);
            format!("state[{state}].{scope}.{name}[{function}]")
        },
        PexMemberKind::Getter { property } => format!(
            "property[{property}].{}.Get",
            side.name(object.properties[property].name)
        ),
        PexMemberKind::Setter { property } => format!(
            "property[{property}].{}.Set",
            side.name(object.properties[property].name)
        ),
    };
    format!("object[{}].{owner}.{member}", id.object)
}

pub(super) fn compare(
    a: &Side<'_>,
    b: &Side<'_>,
    out: &mut Vec<Change>,
    source: bool,
    declarations: Option<&Declarations<'_>>,
) {
    let (left, right) = (members(a), members(b));
    let mut old_sources = Sources::new(a, declarations);
    let mut new_sources = Sources::new(b, declarations);
    for pair in align(left.iter().map(|m| m.key), right.iter().map(|m| m.key)) {
        let old = pair.left.map(|i| &left[i]);
        let new = pair.right.map(|i| &right[i]);
        let name = if let Some(old) = old {
            path(a, old.id)
        } else {
            path(b, new.expect("at least one side").id)
        };
        let start = out.len();
        signature(
            &name,
            a,
            old.map(|m| m.function),
            b,
            new.map(|m| m.function),
            out,
        );
        instructions(&name, a, old, b, new, out);
        if source && out.len() != start {
            let before = old.map(|m| old_sources.recover(m)).transpose();
            let after = new.map(|m| new_sources.recover(m)).transpose();
            if let Some(change) = source_change(&name, before, after) {
                out.push(change);
            }
        }
    }
}

fn source_change(
    name: &str,
    before: Result<Option<String>, String>,
    after: Result<Option<String>, String>,
) -> Option<Change> {
    let mut notes = Vec::new();
    let mut start = 0;
    if let (Ok(left), Ok(right)) = (&before, &after) {
        if left == right {
            return None;
        }
        if let (Some(old), Some(new)) = (left, right)
            && old.len().max(new.len()) > 4096
        {
            // Show the edited region even when the member has a long common
            // preamble. Slicing at a line boundary also keeps UTF-8 intact.
            let mut first_line = 1;
            for (x, y) in old.split_inclusive('\n').zip(new.split_inclusive('\n')) {
                if x != y {
                    break;
                }
                start += x.len();
                first_line += 1;
            }
            notes.push(format!("source excerpt starting at line {first_line}"));
        }
    }
    let mut excerpt = |which: &str, result: Result<Option<String>, String>| match result {
        Ok(source) => source.map(|text| preview(&text[start..], 4096)),
        Err(reason) => {
            notes.push(format!(
                "{which} source unavailable ({})",
                preview(&reason, 180)
            ));
            None
        },
    };
    let mut change = Change::new(
        "source",
        name,
        excerpt("before", before),
        excerpt("after", after),
    );
    if !notes.is_empty() {
        change.detail = Some(notes.join(", "));
    }
    Some(change)
}

fn shape(side: &Side<'_>, function: &PexFunction) -> String {
    format!(
        "{} global={} native={} flags=0x{:08X}",
        side.name(function.return_type_name),
        function.is_global,
        function.is_native,
        function.user_flags
    )
}

fn signature(
    name: &str,
    a: &Side<'_>,
    before: Option<&PexFunction>,
    b: &Side<'_>,
    after: Option<&PexFunction>,
    out: &mut Vec<Change>,
) {
    if let (Some(old), Some(new)) = (before, after) {
        record(
            out,
            "metadata",
            &format!("{name}.documentation"),
            a.name(old.documentation_string),
            b.name(new.documentation_string),
        );
    }
    let left = before.map(|function| shape(a, function));
    let right = after.map(|function| shape(b, function));
    if left != right {
        out.push(Change::new("interface", name, left, right));
    }
    let mut slot_change = |category,
                           role,
                           index,
                           old: Option<(PexStringId, PexStringId)>,
                           new: Option<(PexStringId, PexStringId)>| {
        if old.map(|(name, ty)| (a.key(name), a.key(ty)))
            == new.map(|(name, ty)| (b.key(name), b.key(ty)))
        {
            return;
        }
        let describe =
            |side: &Side<'_>, (name, ty)| format!("{} {}", side.name(ty), side.name(name));
        out.push(Change::new(
            category,
            format!("{name}.{role}[{index}]"),
            old.map(|entry| describe(a, entry)),
            new.map(|entry| describe(b, entry)),
        ));
    };
    let x = before.map_or(&[][..], |f| f.parameters.as_slice());
    let y = after.map_or(&[][..], |f| f.parameters.as_slice());
    for index in 0..x.len().max(y.len()) {
        slot_change(
            "interface",
            "parameter",
            index,
            x.get(index).map(|s| (s.name, s.type_name)),
            y.get(index).map(|s| (s.name, s.type_name)),
        );
    }
    let x = before.map_or(&[][..], |f| f.locals.as_slice());
    let y = after.map_or(&[][..], |f| f.locals.as_slice());
    for index in 0..x.len().max(y.len()) {
        slot_change(
            "code",
            "local",
            index,
            x.get(index).map(|s| (s.name, s.type_name)),
            y.get(index).map(|s| (s.name, s.type_name)),
        );
    }
}

fn equal(a: &Side<'_>, x: &PexInstruction, b: &Side<'_>, y: &PexInstruction) -> bool {
    let same = |p: &[PexValue], q: &[PexValue]| {
        p.len() == q.len() && p.iter().zip(q).all(|(&i, &j)| same_value(a, i, b, j))
    };
    x.opcode == y.opcode
        && same(&x.arguments, &y.arguments)
        && same(&x.variadic_arguments, &y.variadic_arguments)
}

fn render(side: &Side<'_>, inst: &PexInstruction, pc: usize, focus: usize) -> String {
    let mut line = inst.opcode.name().to_owned();
    for &value in &inst.arguments {
        line.push(' ');
        line.push_str(&side.value(value));
    }
    if let Some(target) = inst.branch_target(pc) {
        write!(line, " -> {target}").expect("writing to a String is infallible");
    }
    let args = &inst.variadic_arguments;
    if inst.opcode.has_variadic_arguments() {
        write!(line, " ({} args)", args.len()).expect("writing to a String is infallible");
        if args.len() <= 8 {
            for &value in args {
                line.push(' ');
                line.push_str(&side.value(value));
            }
        } else if let Some(&value) = args.get(focus) {
            write!(line, " [{focus}]={}", side.value(value))
                .expect("writing to a String is infallible");
        }
    }
    line
}

fn instructions(
    name: &str,
    a: &Side<'_>,
    before: Option<&Member<'_>>,
    b: &Side<'_>,
    after: Option<&Member<'_>>,
    out: &mut Vec<Change>,
) {
    let left = before.map_or(&[][..], |member| member.function.instructions.as_slice());
    let right = after.map_or(&[][..], |member| member.function.instructions.as_slice());
    let prefix = left
        .iter()
        .zip(right)
        .take_while(|(i, j)| equal(a, i, b, j))
        .count();
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take_while(|(i, j)| equal(a, i, b, j))
        .count();
    // Pair the changed interval by PC after trimming the shared prefix/suffix.
    // This keeps insertions local without allocating a quadratic edit matrix.
    for pc in prefix..left.len().max(right.len()) - suffix {
        let old = left[..left.len() - suffix].get(pc);
        let new = right[..right.len() - suffix].get(pc);
        if matches!((old,new),(Some(i),Some(j)) if equal(a,i,b,j)) {
            continue;
        }
        let focus = old.zip(new).map_or(0, |(i, j)| {
            i.variadic_arguments
                .iter()
                .zip(&j.variadic_arguments)
                .take_while(|(v, w)| same_value(a, **v, b, **w))
                .count()
        });
        let mut change = Change::new(
            "code",
            name,
            old.map(|i| render(a, i, pc, focus)),
            new.map(|i| render(b, i, pc, focus)),
        );
        change.instruction = Some(pc);
        change.before_offset = old.and_then(|_| before?.offsets.get(pc).copied());
        change.after_offset = new.and_then(|_| after?.offsets.get(pc).copied());
        out.push(change);
    }
}

struct Sources<'a> {
    file: &'a folio_format_pex::PexFile,
    declarations: Option<&'a Declarations<'a>>,
    contexts: HashMap<usize, Result<MemberDecompiler<'a>, String>>,
}

impl<'a> Sources<'a> {
    fn new(side: &Side<'a>, declarations: Option<&'a Declarations<'a>>) -> Self {
        Self {
            file: side.file,
            declarations,
            contexts: HashMap::new(),
        }
    }

    fn recover(&mut self, member: &Member<'_>) -> Result<String, String> {
        // A repeated literal may be many orders of magnitude larger in PSC
        // than its two-byte ID. Keep the mandatory instruction diff available.
        let mut expanded = 0usize;
        for item in &member.function.instructions {
            for value in item.arguments.iter().chain(&item.variadic_arguments) {
                if let PexValue::Identifier(id) | PexValue::String(id) = *value {
                    expanded =
                        expanded.saturating_add(self.file.resolve_string(id).map_or(0, str::len));
                    if expanded > 8 * 1024 * 1024 {
                        return Err("expanded operands exceed 8 MiB".into());
                    }
                }
            }
        }
        let context = self
            .contexts
            .entry(member.id.object)
            .or_insert_with(|| {
                MemberDecompiler::new(self.file, member.id.object, self.declarations)
            })
            .as_ref()
            .map_err(|cause| preview(cause, 180))?;
        let result = context.recover(member.id)?;
        if result.complete {
            Ok(result.source)
        } else {
            Err(result
                .warnings
                .into_iter()
                .next()
                .unwrap_or_else(|| "incomplete recovery".into()))
        }
    }
}
