//! Authoritative compiler intrinsic signatures shared by checking and editor queries.
use std::sync::LazyLock;

use folio_hir::{ParameterDefault, SourceLanguage, Symbol, Type};

static FIND_START: LazyLock<ParameterDefault> =
    LazyLock::new(|| ParameterDefault::Literal("0".into()));
static RFIND_START: LazyLock<ParameterDefault> =
    LazyLock::new(|| ParameterDefault::Literal("-1".into()));

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntrinsicSignature {
    pub name: String,
    pub result: Type,
    pub parameters: Vec<(String, Type, ParameterDefault)>,
    pub callable: bool,
}

/// Array operations use the caller's language regardless of where the array was declared.
pub fn intrinsic_signature(
    name: &str,
    receiver: Option<(&Type, SourceLanguage)>,
) -> Option<IntrinsicSignature> {
    let [get_state, goto_state] = folio_profiles::TargetAbi::SkyrimSe.state_methods();
    let (canonical, result, parameters, callable) = match receiver {
        Some((Type::Array(_), _)) if name.eq_ignore_ascii_case("Length") => {
            ("Length", Type::Int, Vec::new(), false)
        },
        Some((Type::Array(element), language))
            if name.eq_ignore_ascii_case("Find") || name.eq_ignore_ascii_case("RFind") =>
        {
            let reverse = name.eq_ignore_ascii_case("RFind");
            let element = element.as_ref().clone();
            let element = match language {
                SourceLanguage::Reed => crate::semantic::nullable(element),
                SourceLanguage::Papyrus(_) => element,
            };
            (
                if reverse { "RFind" } else { "Find" },
                Type::Int,
                vec![
                    ("akElement".into(), element, ParameterDefault::Required),
                    (
                        "aiStartIndex".into(),
                        Type::Int,
                        if reverse {
                            RFIND_START.clone()
                        } else {
                            FIND_START.clone()
                        },
                    ),
                ],
                true,
            )
        },
        None | Some((Type::Script(_), _)) if name.eq_ignore_ascii_case(get_state) => {
            (get_state, Type::String, Vec::new(), true)
        },
        None | Some((Type::Script(_), _)) if name.eq_ignore_ascii_case(goto_state) => (
            goto_state,
            Type::Void,
            vec![(
                "asNewState".into(),
                Type::String,
                ParameterDefault::Required,
            )],
            true,
        ),
        _ => return None,
    };
    Some(IntrinsicSignature {
        name: canonical.into(),
        result,
        parameters,
        callable,
    })
}

pub(crate) fn intrinsic_candidates(
    receiver: &Type,
    language: SourceLanguage,
    prefix: &str,
) -> Vec<super::CompletionCandidate> {
    let [get_state, goto_state] = folio_profiles::TargetAbi::SkyrimSe.state_methods();
    ["Length", "Find", "RFind", get_state, goto_state]
        .iter()
        .filter(|name| {
            name.get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
        .filter_map(|name| intrinsic_signature(name, Some((receiver, language))))
        .map(|signature| super::CompletionCandidate {
            spelling: None,
            extension: None,
            symbol: Symbol::Intrinsic {
                name: signature.name,
            },
            ty: signature.result,
            definition: None,
        })
        .collect()
}
