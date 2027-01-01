use folio_hir::{Dispatch, ExpressionKind};

use super::{FileId, codes, edit, host, valid};

const LIB: &str = "module Tools;
    pub fn Bigger(n: Int, add: Int = 1): Int => n + add;
    pub fn Score(who: Entity): Int => 1;
    pub fn Empty(): Int => 0;
    pub const Flag: Int = 1;
    fn Hidden(who: Entity): Int => 2;";
const ENTITY: &str = "script Entity; pub fn Score(): String => \"instance\";";

#[test]
fn extensions_keep_static_targets_named_slots_and_defaults() {
    let api = "ScriptName Store\nInt Function Read(Entity who, Int key, Int fallback = 0) Global Native\n";
    let code = "script Client : Entity;
        import extension Tools.{Score, Bigger as Next};
        import extension Store.Read as Get;
        fn Tick(who: Client): Int {
            let title: String = who.Score();
            let total = who.Get(fallback = 3, key = 2).Next();
            total + Store.Read(self, 1) + Tools.Score(who)
        }";
    let view = host(&[code, ENTITY, LIB, api]).view();
    valid(&view);
    let file = FileId(0);
    let declaration = |word| {
        view.definition(file, code.rfind(word).unwrap())
            .unwrap()
            .file
    };
    assert_eq!(declaration("Score()"), FileId(1));
    assert_eq!(declaration("Next()"), FileId(2));
    assert_eq!(declaration("Get("), FileId(3));
    let script = view.script("Client").unwrap();
    let (args, defaults) = script
        .expressions()
        .find_map(|(_, expr)| {
            let ExpressionKind::Call {
                target: Some(target),
                arguments,
                parameter_defaults,
                ..
            } = &expr.kind
            else {
                return None;
            };
            (matches!(&target.dispatch, Dispatch::Global { script } if script == "Store")
                && target.name == "Read"
                && arguments.len() == 3)
                .then_some((arguments, parameter_defaults))
        })
        .unwrap();
    assert_eq!(
        args.iter()
            .filter_map(|arg| arg.parameter)
            .collect::<Vec<_>>(),
        [0, 2, 1]
    );
    assert!(defaults.iter().all(Option::is_none));
}

#[test]
fn optional_extension_skips_the_argument_path_and_accepts_a_scalar_default() {
    let source = "script Client;
        import extension Tools.Score as Points;
        import extension Extra.Plus;
        fn Total(maybe: Entity?): Int {
            var x: Int;
            let n = maybe?.Plus({ x = 1; x }) ?? 0;
            n + (maybe?.Points() ?? 0)
        }";
    let extra = "module Extra; pub fn Plus(e: Entity, value: Int): Int => value;";
    valid(&host(&[source, ENTITY, LIB, extra]).view());
    let bad = source.replace("n + (", "x + (");
    assert_eq!(
        codes(&host(&[&bad, ENTITY, LIB, extra]).view(), 0),
        ["reed.uninitialized"]
    );
}

#[test]
fn extensions_are_fragment_local_and_only_ambiguous_on_a_matching_receiver() {
    let code = "script Client {
        import extension Tools.Bigger as Value;
        import extension Extra.Value;
        fn Get(x: Int): Int => x.Value();
    }
    impl Client { fn Other(x: Int): Int => x.Value(); }";
    let other = "module Extra; pub fn Value(x: String): Int => 2;";
    let mut inputs = host(&[code, ENTITY, LIB, other]);
    assert_eq!(codes(&inputs.view(), 0), ["reed.unknown-function"]);
    inputs
        .apply_batch([edit(3, 2, &other.replace("String", "Int"))])
        .unwrap();
    let errors = codes(&inputs.view(), 0);
    assert!(
        errors.iter().any(|e| e == "reed.ambiguous-extension"),
        "{errors:?}"
    );
    let fixed = code
        .replace("Extra.Value;", "Extra.Value as OtherValue;")
        .replace(
            "impl Client {",
            "impl Client { import extension Extra.Value;",
        );
    inputs.apply_batch([edit(0, 2, &fixed)]).unwrap();
    valid(&inputs.view());
}

#[test]
fn extension_imports_and_arguments_require_valid_receivers() {
    for (import, body, error) in [
        ("extension Tools", "", "reed.import-path"),
        ("extension Tools.Flag", "", "reed.invalid-extension"),
        ("extension Tools.Empty", "", "reed.invalid-extension"),
        ("extension Entity.Score", "", "reed.invalid-extension"),
        ("extension Tools.Hidden", "", "reed.inaccessible-import"),
        (
            "extension Tools.Bigger",
            "n.Bigger(n = 2);",
            "reed.duplicate-argument",
        ),
        (
            "extension Tools.Bigger",
            "Bigger(n);",
            "reed.unknown-function",
        ),
        ("Tools.Bigger", "n.Bigger();", "reed.unknown-function"),
        (
            "extension Tools.Bigger",
            "self.Bigger();",
            "reed.unknown-function",
        ),
        (
            "extension Tools.Score as Points",
            "who.Points();",
            "reed.nullable-receiver",
        ),
    ] {
        let code = format!(
            "script Client; import {import}; fn Run(n: Int, who: Entity?) {{ {body} return; }}"
        );
        let diagnostics = codes(&host(&[&code, ENTITY, LIB]).view(), 0);
        assert_eq!(diagnostics, [error], "{code}");
    }
}
