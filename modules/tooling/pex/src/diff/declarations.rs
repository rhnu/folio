//! Metadata, script contracts and persistent storage are independent changes.
use folio_format_pex::{PexDebugFunctionInfo, PexObject, PexProperty, PexStringId, PexVariable};

use super::{Change, Pair, Side, align, preview, record, same_value};

fn header(a: &Side<'_>, b: &Side<'_>, out: &mut Vec<Change>) {
    let (left, right) = (a.file.header(), b.file.header());
    let version = |v: folio_format_pex::PexVersion| format!("{}.{}", v.major(), v.minor());
    record(
        out,
        "layout",
        "version",
        version(left.pex_version()),
        version(right.pex_version()),
    );
    record(
        out,
        "layout",
        "byte-order",
        format!("{:?}", a.file.layout.endianness()),
        format!("{:?}", b.file.layout.endianness()),
    );
    record(
        out,
        "metadata",
        "compilation-time",
        left.compilation_time().to_string(),
        right.compilation_time().to_string(),
    );
    for (name, x, y) in [
        (
            "source-file",
            left.source_file_name(),
            right.source_file_name(),
        ),
        ("user", left.user_name(), right.user_name()),
        ("computer", left.computer_name(), right.computer_name()),
    ] {
        if x != y {
            record(out, "metadata", name, preview(x, 200), preview(y, 200));
        }
    }
    if a.symbols != b.symbols {
        let first = a
            .symbols
            .iter()
            .zip(&b.symbols)
            .take_while(|(x, y)| x == y)
            .count();
        let describe = |side: &Side<'_>| {
            let entry = side
                .labels
                .get(first)
                .map_or_else(|| "<end>".to_owned(), |label| format!("{label:?}"));
            format!("{} entries, #{first} = {entry}", side.symbols.len())
        };
        record(out, "layout", "string-table", describe(a), describe(b));
    }
    let (left_flags, right_flags) = (&a.file.user_flags, &b.file.user_flags);
    for pair in align(
        left_flags.iter().map(|item| a.key(item.name)),
        right_flags.iter().map(|item| b.key(item.name)),
    ) {
        let old = pair.left.map(|i| &left_flags[i]);
        let new = pair.right.map(|i| &right_flags[i]);
        let before = old.map(|item| item.bit_index.to_string());
        let after = new.map(|item| item.bit_index.to_string());
        if before != after {
            let name = old
                .map(|item| a.name(item.name))
                .or_else(|| new.map(|item| b.name(item.name)))
                .unwrap_or_default();
            out.push(Change::new(
                "interface",
                format!("user-flags.{name}"),
                before,
                after,
            ));
        }
    }
}

pub(super) fn compare(a: &Side<'_>, b: &Side<'_>, out: &mut Vec<Change>) {
    header(a, b, out);
    debug(a, b, out);
    let left = &a.file.objects;
    let right = &b.file.objects;
    for pair in align(
        left.iter().map(|o| a.key(o.name)),
        right.iter().map(|o| b.key(o.name)),
    ) {
        let old = pair.left.map(|i| &left[i]);
        let new = pair.right.map(|i| &right[i]);
        let path = path(
            pair,
            old.map(|obj| a.name(obj.name)),
            new.map(|obj| b.name(obj.name)),
        );
        match (old, new) {
            (Some(x), Some(y)) => {
                record(
                    out,
                    "interface",
                    &format!("{path}.parent"),
                    a.name(x.parent_class_name),
                    b.name(y.parent_class_name),
                );
                record(
                    out,
                    "interface",
                    &format!("{path}.auto-state"),
                    a.name(x.auto_state_name),
                    b.name(y.auto_state_name),
                );
                record(
                    out,
                    "interface",
                    &format!("{path}.flags"),
                    x.user_flags.to_string(),
                    y.user_flags.to_string(),
                );
                record(
                    out,
                    "metadata",
                    &format!("{path}.documentation"),
                    a.name(x.documentation_string),
                    b.name(y.documentation_string),
                );
            },
            _ => out.push(Change::new(
                "interface",
                &path,
                old.map(|_| "script".into()),
                new.map(|_| "script".into()),
            )),
        }
        members(&path, a, old, b, new, out);
    }
}

fn path(pair: Pair, left: Option<&str>, right: Option<&str>) -> String {
    let name = left.or(right).unwrap_or_default();
    let index = pair.left.or(pair.right).unwrap_or_default();
    format!("object[{index}].{name}")
}

fn members(
    path: &str,
    a: &Side<'_>,
    x: Option<&PexObject>,
    b: &Side<'_>,
    y: Option<&PexObject>,
    out: &mut Vec<Change>,
) {
    let left = x.map_or(&[][..], |o| o.variables.as_slice());
    let right = y.map_or(&[][..], |o| o.variables.as_slice());
    for pair in align(
        left.iter().map(|item| a.key(item.name)),
        right.iter().map(|item| b.key(item.name)),
    ) {
        let old = pair.left.map(|i| &left[i]);
        let new = pair.right.map(|i| &right[i]);
        let name = old
            .map(|item| a.name(item.name))
            .or_else(|| new.map(|item| b.name(item.name)))
            .unwrap_or_default();
        if let (Some(old), Some(new)) = (old, new)
            && a.key(old.type_name) == b.key(new.type_name)
            && old.user_flags == new.user_flags
            && same_value(a, old.default_value, b, new.default_value)
        {
            continue;
        }
        let describe = |side: &Side<'_>, var: &PexVariable| {
            format!(
                "{} = {} flags=0x{:08X}",
                side.name(var.type_name),
                side.value(var.default_value),
                var.user_flags
            )
        };
        out.push(Change::new(
            "storage",
            format!("{path}.field.{name}"),
            old.map(|v| describe(a, v)),
            new.map(|v| describe(b, v)),
        ));
    }
    let left = x.map_or(&[][..], |o| o.properties.as_slice());
    let right = y.map_or(&[][..], |o| o.properties.as_slice());
    for pair in align(
        left.iter().map(|item| a.key(item.name)),
        right.iter().map(|item| b.key(item.name)),
    ) {
        let old = pair.left.map(|i| &left[i]);
        let new = pair.right.map(|i| &right[i]);
        let name = old
            .map(|p| a.name(p.name))
            .or_else(|| new.map(|p| b.name(p.name)))
            .unwrap_or_default();
        let base = format!("{path}.property.{name}");
        let shape = |s: &Side<'_>, p: &PexProperty| {
            format!(
                "{} read={} write={} auto={} flags=0x{:08X}",
                s.name(p.type_name),
                p.is_readable,
                p.is_writable,
                p.is_auto,
                p.user_flags
            )
        };
        let before = old.map(|p| shape(a, p));
        let after = new.map(|p| shape(b, p));
        if before != after {
            out.push(Change::new("interface", &base, before, after));
        }
        let before = old.and_then(|p| p.auto_var).map(|id| a.name(id).to_owned());
        let after = new.and_then(|p| p.auto_var).map(|id| b.name(id).to_owned());
        if before != after {
            out.push(Change::new(
                "storage",
                format!("{base}.backing"),
                before,
                after,
            ));
        }
        if let (Some(old), Some(new)) = (old, new) {
            record(
                out,
                "metadata",
                &format!("{base}.documentation"),
                a.name(old.documentation_string),
                b.name(new.documentation_string),
            );
        }
    }
    let left = x.map_or(&[][..], |o| o.states.as_slice());
    let right = y.map_or(&[][..], |o| o.states.as_slice());
    for pair in align(
        left.iter().map(|item| a.key(item.name)),
        right.iter().map(|item| b.key(item.name)),
    ) {
        if pair.left.is_some() && pair.right.is_some() {
            continue;
        }
        let old = pair.left.map(|i| a.name(left[i].name).to_owned());
        let new = pair.right.map(|i| b.name(right[i].name).to_owned());
        out.push(Change::new("interface", format!("{path}.state"), old, new));
    }
}

fn lines(entry: &PexDebugFunctionInfo) -> &[u16] { &entry.instruction_line_map }

fn debug(a: &Side<'_>, b: &Side<'_>, out: &mut Vec<Change>) {
    let (old_info, new_info) = (a.file.debug_info.as_ref(), b.file.debug_info.as_ref());
    let before = old_info.map(|info| info.modification_time.to_string());
    let after = new_info.map(|info| info.modification_time.to_string());
    if before != after {
        out.push(Change::new("metadata", "debug.modified", before, after));
    }
    let left = old_info.map_or(&[][..], |info| info.functions.as_slice());
    let right = new_info.map_or(&[][..], |info| info.functions.as_slice());
    let key = |s: &Side<'_>, entry: &PexDebugFunctionInfo| {
        (
            s.key(entry.object_name),
            s.key(entry.state_name),
            s.key(entry.function_name),
            entry.function_type,
        )
    };
    for pair in align(
        left.iter().map(|r| key(a, r)),
        right.iter().map(|r| key(b, r)),
    ) {
        let old = pair.left.map(|i| &left[i]);
        let new = pair.right.map(|i| &right[i]);
        let first = if let (Some(x), Some(y)) = (old, new) {
            if lines(x) == lines(y) {
                continue;
            }
            lines(x)
                .iter()
                .zip(lines(y))
                .take_while(|(a, b)| a == b)
                .count()
        } else {
            0
        };
        let (side, entry) = if let Some(old) = old {
            (a, old)
        } else {
            (b, new.expect("a debug pair has at least one side"))
        };
        let label = |id: PexStringId| side.name(id);
        let state = label(entry.state_name);
        let path = format!(
            "debug.{}.{}.{}.{:?}",
            label(entry.object_name),
            if state.is_empty() { "<default>" } else { state },
            label(entry.function_name),
            entry.function_type
        );
        let describe = |record: &PexDebugFunctionInfo| {
            let line = lines(record)
                .get(first)
                .map_or_else(|| "<end>".to_owned(), ToString::to_string);
            format!("{} lines, [{first}] = {line}", lines(record).len())
        };
        out.push(Change::new(
            "metadata",
            path,
            old.map(describe),
            new.map(describe),
        ));
    }
}
