//! Hover rendering and URI actions at the protocol boundary.
use std::fmt::Write as _;

use folio_hir::{SourceLanguage, Symbol};
use folio_papyrus::PapyrusDialect;

use super::{Value, settings};
use crate::protocol::percent_decode;

/// Escape user-authored prose before placing it inside trusted navigation Markdown.
pub(super) fn prose(value: &str) -> String {
    let mut escaped = String::new();
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\\' | '\u{60}' | '*' | '_' | '[' | ']' | '(' | ')' | '#' | '!' | '|' => {
                escaped.push('\\');
                escaped.push(ch);
            },
            _ => escaped.push(ch),
        }
    }
    escaped
}

pub(super) fn encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            write!(encoded, "%{byte:02X}").expect("formatting into String cannot fail");
        }
    }
    encoded
}

pub(super) fn command_link(title: &str, command: &str, arguments: &Value) -> String {
    format!(
        "[{}](command:{command}?{})",
        prose(title),
        encode(&arguments.to_string())
    )
}

/// A variable-length fence keeps literal defaults inside the highlighted code.
fn code(value: &str, language: SourceLanguage) -> String {
    let (mode, value) = match language {
        SourceLanguage::Papyrus(dialect) => ("papyrus", readable_declaration(value, dialect)),
        SourceLanguage::Reed => ("reed", value.to_owned()),
    };
    let longest = value.split(|ch| ch != '~').map(str::len).max().unwrap_or(0);
    let fence = "~".repeat(longest.max(2) + 1);
    format!("{fence}{mode}\n{value}\n{fence}")
}

/// Break long parameter lists at CST-equivalent token boundaries, never inside literals.
fn readable_declaration(value: &str, dialect: PapyrusDialect) -> String {
    let mut lines = Vec::new();
    for line in value.lines() {
        if line.chars().count() <= 88 {
            lines.push(line.to_owned());
            continue;
        }
        let tokens = folio_papyrus::lex(line, dialect);
        let mut depth = 0usize;
        let mut open = None;
        let mut close = None;
        let mut commas = Vec::new();
        for token in tokens {
            match token.kind {
                folio_papyrus::SyntaxKind::LParen => {
                    if depth == 0 {
                        open = Some(token.range.end);
                    }
                    depth += 1;
                },
                folio_papyrus::SyntaxKind::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        close = Some(token.range.start);
                        break;
                    }
                },
                folio_papyrus::SyntaxKind::Comma if depth == 1 => commas.push(token.range.start),
                _ => {},
            }
        }
        let (Some(open), Some(close)) = (open, close) else {
            lines.push(line.to_owned());
            continue;
        };
        if commas.is_empty() {
            lines.push(line.to_owned());
            continue;
        }
        let mut result = format!("{} \\\n", &line[..open]);
        let mut start = open;
        for end in commas {
            writeln!(result, "    {}, \\", line[start..end].trim())
                .expect("formatting into String cannot fail");
            start = end + 1;
        }
        write!(
            result,
            "    {} \\\n{}",
            line[start..close].trim(),
            &line[close..]
        )
        .expect("formatting into String cannot fail");
        lines.push(result);
    }
    lines.join("\n")
}

fn owner(item: &folio_ide::Hover) -> Option<String> {
    let mut name = item.owner_script.clone()?;
    if let Some(
        Symbol::StateMember { state: group, .. }
        | Symbol::Variant {
            enumeration: group, ..
        },
    ) = &item.symbol
    {
        name.push('.');
        name.push_str(group);
    }
    Some(name)
}

/// The declaration is already the completion's detail field. Keep the secondary
/// panel compact, with no command links or duplicate signature.
pub(super) fn completion_documentation(
    item: &folio_ide::Hover,
    settings: &settings::HoverSettings,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(ty) = &item.type_info {
        parts.push(format!("{}  {}", ty.label(), ty.value()));
    }
    if settings.documentation {
        parts.extend(item.documentation.iter().cloned());
    }
    if settings.details {
        parts.extend(item.details.iter().cloned());
        if let Some(name) = owner(item) {
            parts.push(format!("Declared in {name}"));
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub(super) fn hover_text(
    item: &folio_ide::Hover,
    origin: Option<&str>,
    settings: &settings::EditorSettings,
    markdown: bool,
    links: &[String],
) -> String {
    let language = item.source;
    let text = |value: &str| {
        if markdown {
            prose(value)
        } else {
            value.to_owned()
        }
    };
    let mut header = Vec::new();
    if settings.hover.details {
        let context = owner(item).unwrap_or_else(|| match (language, &item.language) {
            (SourceLanguage::Reed, _) => "Reed".into(),
            (SourceLanguage::Papyrus(PapyrusDialect::Skyrim), Some(_)) => "Skyrim Papyrus".into(),
            (SourceLanguage::Papyrus(_), None) => "Papyrus".into(),
        });
        header.push(text(&context));
    }
    header.push(if markdown {
        code(&item.declaration, language)
    } else {
        item.declaration.clone()
    });
    // A nullable read or narrowed use is part of the contract even in compact mode.
    if let Some(ty) = &item.type_info {
        header.push(if markdown {
            format!("**{}**  {}", ty.label(), text(&ty.value()))
        } else {
            format!("{}  {}", ty.label(), ty.value())
        });
    }
    let mut sections = vec![header.join("\n\n")];
    if settings.hover.documentation
        && let Some(documentation) = &item.documentation
    {
        let mut doc = if markdown {
            documentation
                .lines()
                .map(prose)
                .collect::<Vec<_>>()
                .join("  \n")
        } else {
            documentation.clone()
        };
        if let Some(help) = &item.language {
            if let Some(example) = help.example {
                doc.push_str("\n\n");
                doc.push_str(&if markdown {
                    code(example, language)
                } else {
                    example.into()
                });
            }
            doc.push_str("\n\n");
            append_reference(&mut doc, help, language, markdown);
        }
        sections.push(doc);
    }
    if settings.hover.details {
        let mut footer = item
            .details
            .iter()
            .map(|detail| text(detail))
            .collect::<Vec<_>>();
        if let Some(origin) = origin {
            footer.push(text(origin));
        }
        if markdown && !links.is_empty() {
            footer.push(links.join("  |  "));
        }
        if !footer.is_empty() {
            sections.push(footer.join("\n\n"));
        }
    }
    sections.join(if markdown { "\n\n---\n\n" } else { "\n\n" })
}

/// Append a trusted reference using the client's supported prose format.
fn append_reference(
    text: &mut String,
    help: &folio_ide::LanguageHelp,
    language: SourceLanguage,
    markdown: bool,
) {
    let label = match language {
        SourceLanguage::Papyrus(PapyrusDialect::Skyrim) => "Creation Kit reference (Skyrim)",
        SourceLanguage::Reed => "Reed language guide",
    };
    let url = help.reference_url;
    if markdown {
        write!(text, "[{label}]({url})")
    } else {
        write!(text, "{label}: {url}")
    }
    .expect("formatting into String cannot fail");
}

pub(super) fn virtual_uri(project: &str, owner: &str) -> String {
    format!("folio-declaration:/{project}/{}.psc", encode(owner))
}

pub(super) fn module_uri(project: &str, name: &str) -> String {
    format!("folio-declaration:/{project}/{}.reed", encode(name))
}

/// The project component is an opaque identifier, never a filesystem path.
pub(super) fn virtual_project(uri: &str) -> Option<&str> {
    let (project, _) = uri.strip_prefix("folio-declaration:/")?.split_once('/')?;
    (!project.is_empty()
        && project
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then_some(project)
}

pub(super) fn virtual_owner(uri: &str) -> Option<(String, SourceLanguage)> {
    virtual_project(uri)?;
    let (_, path) = uri.strip_prefix("folio-declaration:/")?.split_once('/')?;
    let (encoded, extension) = path.rsplit_once('.')?;
    let language = if extension.eq_ignore_ascii_case("reed") {
        SourceLanguage::Reed
    } else if extension.eq_ignore_ascii_case("psc") {
        SourceLanguage::default()
    } else {
        return None;
    };
    let owner = percent_decode(encoded)?;
    (!owner.is_empty() && !owner.contains(['/', '\\', '?', '#'])).then_some((owner, language))
}

#[cfg(test)]
mod tests;
