use clap::Args;
use folio_format_pex::{PexFile, PexMemberId, PexMemberKind};

use super::Failure;

#[derive(Debug, Args, Default)]
pub(super) struct Selection {
    /// Select a script by its declared object name.
    #[arg(long)]
    pub object: Option<String>,
    /// Function, `State.Function`, `.DefaultStateFunction`, `Property.Get` or `Property.Set`.
    #[arg(long)]
    pub member: Option<String>,
    /// Restrict functions to this state. An empty string selects the default state.
    #[arg(long)]
    pub state: Option<String>,
}

impl Selection {
    pub(super) fn objects(&self, file: &PexFile) -> Vec<usize> {
        file.objects
            .iter()
            .enumerate()
            .filter_map(|(i, object)| {
                self.object
                    .as_ref()
                    .is_none_or(|name| {
                        file.resolve_string(object.name)
                            .is_some_and(|s| s.eq_ignore_ascii_case(name))
                    })
                    .then_some(i)
            })
            .collect()
    }

    pub(super) fn members(&self, file: &PexFile) -> Option<Vec<PexMemberId>> {
        if self.member.is_none() && self.state.is_none() {
            return None;
        }
        let objects: std::collections::HashSet<_> = self.objects(file).into_iter().collect();
        Some(
            file.member_ids()
                .filter(|id| {
                    if !objects.contains(&id.object) {
                        return false;
                    }
                    let state = match id.kind {
                        PexMemberKind::State { state, .. } => {
                            file.resolve_string(file.objects[id.object].states[state].name)
                        },
                        _ => None,
                    };
                    if self
                        .state
                        .as_ref()
                        .is_some_and(|s| !state.is_some_and(|name| name.eq_ignore_ascii_case(s)))
                    {
                        return false;
                    }
                    let Some(pattern) = &self.member else {
                        return true;
                    };
                    if let Some(name) = pattern.strip_prefix('.') {
                        return state == Some("")
                            && file
                                .member_name(*id)
                                .is_some_and(|s| s.eq_ignore_ascii_case(name));
                    }
                    file.member_name(*id)
                        .is_some_and(|s| s.eq_ignore_ascii_case(pattern))
                        || (state.is_some()
                            && !pattern.contains('.')
                            && file
                                .function(*id)
                                .and_then(|f| file.resolve_string(f.name))
                                .is_some_and(|name| name.eq_ignore_ascii_case(pattern)))
                })
                .collect(),
        )
    }

    pub(super) fn single(&self, file: &PexFile) -> Result<(usize, Option<PexMemberId>), Failure> {
        if self.member.is_some() {
            let members = self.members(file).unwrap_or_default();
            return match members.as_slice() {
                [id] => Ok((id.object, Some(*id))),
                [] => Err(Failure::invalid("no matching member")),
                _ => Err(Failure::invalid(format!(
                    "ambiguous member, select an object and qualify its name: {}",
                    members
                        .iter()
                        .filter_map(|id| file.member_name(*id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))),
            };
        }
        if self.state.is_some() {
            return Err(Failure::invalid(
                "select a --member to export one function from a state",
            ));
        }
        match self.objects(file).as_slice() {
            [id] => Ok((*id, None)),
            [] => Err(Failure::invalid("no matching script object")),
            _ => Err(Failure::invalid(
                "multiple objects, select one with --object",
            )),
        }
    }
}
