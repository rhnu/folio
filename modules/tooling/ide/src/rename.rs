//! Project rename is accepted only after rechecking the complete edited semantic input.
use std::collections::{BTreeMap, HashMap};

use folio_hir::{MemberKind, MemberNamespace, SourceLanguage, Symbol};
use folio_source::{FileId, SourceSpan, TextRange};

use crate::{
    IdeSnapshot,
    navigation::{self, SymbolOccurrence, name, same},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RenameError {
    NoSymbol,
    UnsupportedSymbol,
    IncompleteAnalysis,
    InvalidName,
    Collision,
    UnverifiableEdit,
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoSymbol => "No resolved symbol at this position",
            Self::UnsupportedSymbol => {
                "Only verifiable project members, local variables, and parameters can be renamed"
            },
            Self::IncompleteAnalysis => "Fix project analysis errors before renaming",
            Self::InvalidName => {
                "The new name must be a valid identifier in the declaring language"
            },
            Self::Collision => "The new name conflicts with a visible declaration",
            Self::UnverifiableEdit => "The edited project does not preserve semantic bindings",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenameTarget {
    pub symbol: Symbol,
    pub span: SourceSpan,
    pub placeholder: String,
    pub definition: SourceSpan,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenameEdit {
    pub span: SourceSpan,
    pub replacement: String,
}

/// Select a project symbol whose definition and rename safety can be verified.
///
/// # Errors
/// Returns an error when analysis is incomplete or the selected symbol cannot be safely renamed.
pub fn prepare_rename(
    view: &IdeSnapshot,
    file: FileId,
    byte: usize,
) -> Result<RenameTarget, RenameError> {
    if view.has_source_issues || view.analysis.has_errors() {
        return Err(RenameError::IncompleteAnalysis);
    }
    let target = crate::symbol_at(view, file, byte).ok_or(RenameError::NoSymbol)?;
    let definition = target.definition.ok_or(RenameError::UnsupportedSymbol)?;
    if view.analysis.reed_module(file).is_some()
        || view.analysis.reed_module(definition.file).is_some()
    {
        return Err(RenameError::UnsupportedSymbol);
    }
    let script = view
        .analysis
        .script_at(definition.file, definition.range.start)
        .ok_or(RenameError::UnsupportedSymbol)?;
    let spelling =
        crate::reed::spelling(&view.analysis, definition).ok_or(RenameError::UnverifiableEdit)?;
    if crate::reed::import_alias(view, target.span, definition) {
        // An explicit import alias needs a different edit from its target.
        return Err(RenameError::UnsupportedSymbol);
    }
    match &target.symbol {
        Symbol::Local { .. } => {},
        Symbol::State { .. }
        | Symbol::Enum { .. }
        | Symbol::Variant { .. }
        | Symbol::Form { .. }
        | Symbol::ModEvent { .. }
            if script.language == SourceLanguage::Reed => {},
        Symbol::Parameter { owner, .. } => {
            let member = crate::symbols::find_member(&script, owner)
                .ok_or(RenameError::UnsupportedSymbol)?;
            if matches!(
                member.kind,
                MemberKind::Function { native: true, .. }
                    | MemberKind::Function { event: true, .. }
            ) {
                return Err(RenameError::UnsupportedSymbol);
            }
        },
        Symbol::Member {
            namespace,
            script: owner,
            name,
        } => {
            let member = script
                .members
                .iter()
                .find(|item| same(&item.symbol, &target.symbol))
                .ok_or(RenameError::UnsupportedSymbol)?;
            let reed = script.language == SourceLanguage::Reed;
            if matches!(member.kind, MemberKind::Function { native: true, .. })
                || (matches!(member.kind, MemberKind::Function { event: true, .. })
                    && !explicit_reed_event(view, definition))
                || crate::implementation_symbols(view, &target.symbol)
                    .iter()
                    .any(|implementation| {
                        !reed || !own_state_method(implementation, &target.symbol)
                    })
            {
                return Err(RenameError::UnsupportedSymbol);
            }
            if script
                .inherited_members()
                .any(|item| member_matches(&item.symbol, *namespace, name))
            {
                return Err(RenameError::UnsupportedSymbol);
            }
            if external_conflict(view, owner, *namespace, name)? {
                return Err(RenameError::UnsupportedSymbol);
            }
        },
        _ => return Err(RenameError::UnsupportedSymbol),
    }
    tracing::debug!(?file,byte,symbol=?target.symbol,"rename target validated");
    Ok(RenameTarget {
        placeholder: spelling.to_owned(),
        symbol: target.symbol,
        span: target.span,
        definition,
    })
}

// A bare event can have an engine-defined name even without a selected SDK.
fn explicit_reed_event(view: &IdeSnapshot, definition: SourceSpan) -> bool {
    view.analysis
        .reed_parse(definition.file)
        .is_some_and(|parse| {
            parse
                .fragments
                .iter()
                .flat_map(|part| &part.members)
                .any(|member| {
                    member.name.range == definition.range && member.modifiers.has("export")
                })
        })
}

fn own_state_method(symbol: &Symbol, target: &Symbol) -> bool {
    matches!((symbol, target),
        (Symbol::StateMember { script, name, .. },
         Symbol::Member { namespace: MemberNamespace::Callable, script: owner, name: method })
            if script == owner && name == method)
}

fn external_conflict(
    view: &IdeSnapshot,
    owner: &str,
    namespace: MemberNamespace,
    name: &str,
) -> Result<bool, RenameError> {
    view.hierarchy()
        .and_then(|index| index.external_conflict(view, owner, namespace, name))
        .ok_or(RenameError::IncompleteAnalysis)
}

/// Rename the selected symbol only when complete reanalysis preserves every binding.
///
/// # Errors
/// Returns an error for an invalid name, collisions, incomplete analysis, or edits whose bindings cannot be verified.
pub fn rename(
    view: &IdeSnapshot,
    file: FileId,
    byte: usize,
    new_name: &str,
) -> Result<Vec<RenameEdit>, RenameError> {
    let target = prepare_rename(view, file, byte)?;
    let language = view
        .analysis
        .language(target.definition.file)
        .ok_or(RenameError::IncompleteAnalysis)?;
    let valid = match language {
        SourceLanguage::Papyrus(dialect) => dialect.is_identifier(new_name),
        SourceLanguage::Reed => folio_reed::is_identifier(new_name),
    };
    if !valid {
        return Err(RenameError::InvalidName);
    }
    let occurrence = SymbolOccurrence {
        symbol: target.symbol.clone(),
        span: target.span,
        definition: Some(target.definition),
    };
    let mut spans = navigation::references_to(view, &occurrence, true);
    // State implementations dispatch through their empty-state declaration.
    // prepare_rename has excluded overrides in any other script.
    if language == SourceLanguage::Reed && matches!(target.symbol, Symbol::Member { .. }) {
        for implementation in crate::implementation_symbols(view, &target.symbol) {
            spans.extend(navigation::references_of(view, &implementation, true));
        }
        spans.sort_by_key(|at| (at.file, at.range.start, at.range.end));
        spans.dedup();
    }
    if let Symbol::State { script, name } = &target.symbol
        && view.analysis.script(script).is_some_and(|owner| {
            owner
                .states
                .iter()
                .any(|state| state.name != *name && state.name.eq_ignore_ascii_case(new_name))
        })
    {
        return Err(RenameError::Collision);
    }
    // A use of "import A.Work as Run" retains the local spelling "Run".
    spans.retain(|at| !crate::reed::import_alias(view, *at, target.definition));
    if spans.is_empty() {
        return Err(RenameError::UnverifiableEdit);
    }
    let (edited, offsets, edits) = edited_project(view, &spans, new_name)?;
    // Source names with distinct case can map to distinct runtime identities.
    // Read the new identity from the declaration after binding the edited inputs.
    let mapped = offsets.span(target.definition);
    let revised = crate::symbol_at(&edited, mapped.file, mapped.range.start)
        .filter(|item| item.span == mapped && item.definition == Some(mapped))
        .ok_or(RenameError::UnverifiableEdit)?;
    let runtime_name = name(&revised.symbol);
    // Local collisions depend on lexical scope. The edited-project analysis and
    // occurrence checks below reject overlapping declarations and captured uses.
    if let Symbol::Member {
        script: owner,
        namespace,
        ..
    } = &target.symbol
    {
        let abi = match language.dialect() {
            folio_papyrus::PapyrusDialect::Skyrim => folio_profiles::TargetAbi::SkyrimSe,
        };
        if (*namespace == MemberNamespace::Callable && abi.is_state_method(runtime_name))
            || external_conflict(view, owner, *namespace, runtime_name)?
        {
            return Err(RenameError::Collision);
        }
        for file in view.analysis.file_ids() {
            for script in view.analysis.owners_in_file(file) {
                let Some(script_name) = script.name.as_ref().filter(|n| n.span.file == file) else {
                    continue;
                };
                if (script_name.text.eq_ignore_ascii_case(owner)
                    || navigation::derives(view, &script_name.text, owner)
                    || navigation::derives(view, owner, &script_name.text))
                    && script
                        .members
                        .iter()
                        .chain(script.inherited_members())
                        .any(|item| {
                            !same(&item.symbol, &target.symbol)
                                && !own_state_method(&item.symbol, &target.symbol)
                                && member_matches(&item.symbol, *namespace, runtime_name)
                        })
                {
                    return Err(RenameError::Collision);
                }
            }
        }
    }
    verify_bindings(view, &edited, &target, runtime_name, &offsets)?;
    tracing::info!(edits=edits.len(),symbol=?target.symbol,"verified project rename");
    Ok(edits)
}

/// Replacement identifiers cannot add or remove occurrences. Compare both
/// sorted lists in source order, including unrelated names and their definitions.
fn verify_bindings(
    view: &IdeSnapshot,
    edited: &IdeSnapshot,
    target: &RenameTarget,
    new_name: &str,
    offsets: &OffsetMap,
) -> Result<(), RenameError> {
    for file in view.analysis.file_ids() {
        let originals = view
            .occurrences(file)
            .ok_or(RenameError::UnverifiableEdit)?;
        let revised = edited
            .occurrences(file)
            .ok_or(RenameError::UnverifiableEdit)?;
        if revised.len() != originals.len() {
            return Err(RenameError::UnverifiableEdit);
        }
        for (index, (original, actual)) in originals.iter().zip(revised).enumerate() {
            if index.is_multiple_of(64) && view.is_cancelled() {
                return Err(RenameError::UnverifiableEdit);
            }
            let mut expected = if matches!(
                target.symbol,
                Symbol::Local { .. } | Symbol::Parameter { .. }
            ) && original.definition != Some(target.definition)
            {
                original.symbol.clone()
            } else {
                renamed_symbol(&original.symbol, &target.symbol, new_name)
            };
            // Local identity is its declaration offset; edits before it move that identity.
            if let Symbol::Local { identity, .. } = &mut expected {
                *identity = offsets.map(
                    original.definition.map_or(file, |span| span.file),
                    *identity,
                );
            }
            // Renaming x in (x, X) can also free X's original runtime name.
            // For a source parameter the owning callable and exact mapped
            // declaration below identify the binding independently of encoding.
            let same_binding = match (&actual.symbol, &expected) {
                (Symbol::Parameter { owner: left, .. }, Symbol::Parameter { owner: right, .. })
                    if original.definition.is_some_and(|at| {
                        view.analysis.language(at.file) == Some(SourceLanguage::Reed)
                    }) =>
                {
                    same(left, right)
                },
                _ => same(&actual.symbol, &expected),
            };
            if actual.span != offsets.span(original.span)
                || actual.definition != original.definition.map(|span| offsets.span(span))
                || !same_binding
            {
                return Err(RenameError::UnverifiableEdit);
            }
        }
    }
    Ok(())
}

/// Each pair records the original and edited byte offsets immediately after a name.
#[derive(Default)]
struct OffsetMap {
    ends: BTreeMap<FileId, Vec<(usize, usize)>>,
    // In `.x` the dot end and identifier start coincide. After expansion
    // `label = value` has two distinct boundaries at that position.
    expanded: HashMap<SourceSpan, TextRange>,
}

impl OffsetMap {
    fn span(&self, span: SourceSpan) -> SourceSpan {
        if let Some(&range) = self.expanded.get(&span) {
            return SourceSpan { range, ..span };
        }
        SourceSpan {
            file: span.file,
            range: TextRange {
                start: self.map(span.file, span.range.start),
                end: self.map(span.file, span.range.end),
            },
        }
    }

    fn map(&self, file: FileId, byte: usize) -> usize {
        let Some(ends) = self.ends.get(&file) else {
            return byte;
        };
        let count = ends.partition_point(|&(end, _)| end <= byte);
        let Some(&(old, new)) = ends[..count].last() else {
            return byte;
        };
        new + (byte - old)
    }
}

/// Both occurrences are present in the project even though the identifier is written once.
fn shorthand(parse: &folio_reed::Parse, span: SourceSpan) -> Option<(SourceSpan, SourceSpan)> {
    let dot = parse
        .shorthand_dot(span.range.start)
        .or_else(|| parse.shorthand_dot(span.range.end))?;
    let name = dot.parent()?.last_token()?;
    let at = |token| SourceSpan {
        file: span.file,
        range: crate::reed::token_range(token),
    };
    Some((at(&dot), at(&name)))
}

fn expand_argument(
    text: &str,
    dot: SourceSpan,
    name: SourceSpan,
    change_label: bool,
    new_name: &str,
    output_start: usize,
    offsets: &mut OffsetMap,
) -> RenameEdit {
    let old_name = &text[name.range.start..name.range.end];
    if old_name == new_name {
        return RenameEdit {
            span: name,
            replacement: new_name.to_owned(),
        };
    }
    let (label, value) = if change_label {
        (new_name, old_name)
    } else {
        (old_name, new_name)
    };
    let trivia = &text[dot.range.end..name.range.start];
    let gap = if trivia.is_empty() { " " } else { trivia };
    let replacement = format!("{label} ={gap}{value}");
    let end = output_start + replacement.len();
    offsets.expanded.insert(
        dot,
        TextRange {
            start: output_start,
            end: output_start + label.len(),
        },
    );
    offsets.expanded.insert(
        name,
        TextRange {
            start: end - value.len(),
            end,
        },
    );
    RenameEdit {
        span: SourceSpan {
            file: dot.file,
            range: TextRange {
                start: dot.range.start,
                end: name.range.end,
            },
        },
        replacement,
    }
}

/// References arrive sorted and deduplicated by file and range. Copy untouched
/// text once and record cumulative positions while applying the replacements.
fn edited_project(
    view: &IdeSnapshot,
    spans: &[SourceSpan],
    new_name: &str,
) -> Result<(IdeSnapshot, OffsetMap, Vec<RenameEdit>), RenameError> {
    let mut offsets = OffsetMap::default();
    let mut replacements = BTreeMap::new();
    let mut edits = Vec::with_capacity(spans.len());
    for group in spans.chunk_by(|a, b| a.file == b.file) {
        if view.is_cancelled() {
            return Err(RenameError::UnverifiableEdit);
        }
        let file = group[0].file;
        let text = view
            .analysis
            .text(file)
            .ok_or(RenameError::IncompleteAnalysis)?;
        let mut output = String::with_capacity(text.len());
        let mut ends = Vec::with_capacity(group.len());
        let mut last = 0;
        let parse = view.analysis.reed_parse(file);
        let mut sites = group.iter().copied().peekable();
        while let Some(span) = sites.next() {
            let mut edit = RenameEdit {
                span,
                replacement: new_name.into(),
            };
            if let Some((dot, name)) = parse.as_ref().and_then(|parse| shorthand(parse, span)) {
                if span == dot && sites.peek() == Some(&name) {
                    // Recursion can pass a parameter to itself. Keep its shorthand.
                    sites.next();
                    edit.span = name;
                } else {
                    let start = dot
                        .range
                        .start
                        .checked_sub(last)
                        .ok_or(RenameError::UnverifiableEdit)?;
                    edit = expand_argument(
                        text,
                        dot,
                        name,
                        span == dot,
                        new_name,
                        output.len() + start,
                        &mut offsets,
                    );
                }
            }
            output.push_str(
                text.get(last..edit.span.range.start)
                    .ok_or(RenameError::UnverifiableEdit)?,
            );
            output.push_str(&edit.replacement);
            last = edit.span.range.end;
            ends.push((last, output.len()));
            edits.push(edit);
        }
        output.push_str(text.get(last..).ok_or(RenameError::UnverifiableEdit)?);
        offsets.ends.insert(file, ends);
        replacements.insert(file, output.into());
    }
    let edited = view
        .preview(replacements)
        .ok_or(RenameError::UnverifiableEdit)?;
    if edited.analysis.has_errors() {
        return Err(RenameError::Collision);
    }
    Ok((edited, offsets, edits))
}

/// A callable and a property with the same spelling can both be visible.
fn member_matches(symbol: &Symbol, namespace: MemberNamespace, candidate: &str) -> bool {
    let kind = match symbol {
        Symbol::Member { namespace, .. } => *namespace,
        Symbol::StateMember { .. } => MemberNamespace::Callable,
        _ => return false,
    };
    kind == namespace && name(symbol).eq_ignore_ascii_case(candidate)
}

fn renamed_symbol(symbol: &Symbol, target: &Symbol, new_name: &str) -> Symbol {
    fn update(symbol: &mut Symbol, target: &Symbol, new_name: &str) {
        if same(symbol, target) || own_state_method(symbol, target) {
            if let Symbol::Local { name, .. }
            | Symbol::Parameter { name, .. }
            | Symbol::Enum { name, .. }
            | Symbol::Variant { name, .. }
            | Symbol::Form { name, .. }
            | Symbol::ModEvent { name, .. }
            | Symbol::State { name, .. }
            | Symbol::StateMember { name, .. }
            | Symbol::Member { name, .. } = symbol
            {
                new_name.clone_into(name);
            }
            return;
        }
        match symbol {
            Symbol::Variant {
                script,
                enumeration,
                ..
            } if matches!(target, Symbol::Enum { script: owner, name } if owner == script && name == enumeration) =>
            {
                new_name.clone_into(enumeration);
            },
            Symbol::StateMember { script, state, .. } if matches!(target, Symbol::State { script: owner, name } if owner == script && name == state) =>
            {
                new_name.clone_into(state);
            },
            Symbol::PropertyAccessor {
                script, property, ..
            } => {
                let owner = Symbol::Member {
                    namespace: MemberNamespace::Property,
                    script: script.clone(),
                    name: property.clone(),
                };
                if same(&owner, target) {
                    new_name.clone_into(property);
                }
            },
            Symbol::Local { owner, .. } | Symbol::Parameter { owner, .. } => {
                update(owner, target, new_name);
            },
            _ => {},
        }
    }
    let mut result = symbol.clone();
    update(&mut result, target, new_name);
    result
}

#[cfg(test)]
mod tests;
