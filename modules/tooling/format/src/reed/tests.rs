use folio_profiles::SourceLanguage;

use super::format_reed;
use crate::{FormatError, format_document};

/// Formatting a saved file a second time should produce no edit.
fn formatted(text: &str) -> String {
    let first = format_document(text, SourceLanguage::Reed).unwrap();
    assert_eq!(format_reed(&first).unwrap(), first);
    first
}

#[test]
fn groups_fragments_and_preserves_single_expression_members() {
    let source = "script A:Base{@editor export property Count:Int=1{private set;}event OnInit();}impl A{pub fn Add(x:Int,y:Int=1):Int=>x+y;}module M{inline fn Read()=>-1;}";
    assert_eq!(
        formatted(source),
        "script A : Base {\n    @editor\n    export property Count: Int = 1 {\n        private set;\n    }\n    event OnInit();\n}\n\nimpl A {\n    pub fn Add(x: Int, y: Int = 1): Int => x + y;\n}\n\nmodule M {\n    inline fn Read() => -1;\n}\n"
    );
}

#[test]
fn shorthand_arguments_stay_attached_to_their_dots() {
    let text = formatted("script S;fn Read()=>Api . Run( . scene, .stage ,extra=value . field);");
    assert!(
        text.contains("Api.Run(.scene, .stage, extra = value.field)"),
        "{text}"
    );
}

#[test]
fn grouped_imports_keep_single_line_lists_and_indent_multiline_members_once() {
    let text = formatted(
        "impl S { import Tools . {Read,Write as Send, };import More.{ A,\nB as Next, // note\nC, };fn Update(); }",
    );
    assert!(text.contains("import Tools.{Read, Write as Send,};"));
    assert!(text.contains("    import More.{\n        A,\n        B as Next, // note\n        C,\n    };\n\n    fn Update();"));
}

#[test]
fn receiver_imports_binding_lists_and_membership_preserve_their_tokens() {
    let text = formatted(
        "script S;import extension Tools . {Use as TryUse,Go};fn Test(){let a=One(),\nb=Two(a)\nelse return;cache??=b;if let x=a.Item,y=x.Item {if y.Level !in 1 ..= 8 {return;}y.Go();}}",
    );
    assert!(text.contains("import extension Tools.{Use as TryUse, Go};"));
    assert!(text.contains("let a = One(),\n        b = Two(a)\n    else return;"));
    assert!(text.contains("cache ??= b;"));
    assert!(text.contains("if let x = a.Item, y = x.Item {"));
    assert!(text.contains("if y.Level !in 1..=8 { return; }"));
}

#[test]
fn guard_clauses_and_checked_slots_format_in_their_own_context() {
    let text = formatted(
        "script S;fn Test(){guard let slots=Load(),\nlet owner=slots ?[ 0 ],\nowner.IsReady()\nelse return;for let(i,item)in slots{guard item!=owner else{continue;}Use(i,item);}match slots{[(owner),other]if other!=none=>Use(1,other),_=>return,}}",
    );
    assert!(text.contains("guard let slots = Load(),\n        let owner = slots?[0],\n        owner.IsReady()\n    else return;"));
    assert!(
        text.contains(
            "for let (i, item) in slots {\n        guard item != owner else { continue; }"
        )
    );
    assert!(text.contains("[(owner), other] if other != none => Use(1, other),"));
    assert!(formatted("script S;fn X()=>xs as S[]? [0];").contains("S[]? [0]"));
    let matched = formatted("script S;fn X()=>\nmatch xs{[x]if x>0=>x,_=>0,};");
    assert!(
        matched.contains("\n    match xs {\n        [x] if x > 0 => x,\n        _ => 0,\n    };")
    );
}

#[test]
fn short_exits_and_event_parameters_remain_on_their_owning_lines() {
    let text = formatted(
        r#"module Events{pub event Added(actor:Form?,threadId:Int)="PlayerTrack_Added";}
        script S{event OnEffectStart( _,caster ){let target=caster else return;let[..,a,b]=X()else return "";}
        fn Apply(){for x in actors.Reversed(){let y=x else continue;let z=y.Actor else break;}
        if(Extra.Hand|Extra.Foot)in mask{mask|=More;}if none in actors{mask&=Less;}}}"#,
    );
    assert!(
        text.contains(r#"pub event Added(actor: Form?, threadId: Int) = "PlayerTrack_Added";"#)
    );
    assert!(
        text.contains("event OnEffectStart(_, caster) {\n        let target = caster else return;")
    );
    assert!(text.contains(r#"let [.., a, b] = X() else return "";"#));
    assert!(text.contains("let y = x else continue;\n            let z = y.Actor else break;"));
    assert!(text.contains("if (Extra.Hand | Extra.Foot) in mask { mask |= More; }"));
    assert!(text.contains("if none in actors { mask &= Less; }"));
}

#[test]
fn file_scope_keeps_imports_local_and_formats_null_guards_and_calls() {
    let source = "impl A;import M.N as Next;import Math;fn Tick(data:Int[]?,other:A?) {let arr=data else{return;};let n=if arr.Length>0{arr[0]}else{0};other?.Set(value=Next(-n),offset=+2);}";
    assert_eq!(
        formatted(source),
        "impl A;\n\nimport M.N as Next;\nimport Math;\n\nfn Tick(data: Int[]?, other: A?) {\n    let arr = data else { return; };\n    let n = if arr.Length > 0 { arr[0] } else { 0 };\n    other?.Set(value = Next(-n), offset = +2);\n}\n"
    );
}

#[test]
fn retains_comment_and_string_bytes_and_windows_line_endings() {
    let source = "// heading \r\nscript S{fn Tick(){/* a\r\n \t b */Debug.Trace(\"雪 // {  }  🦊\"); // tail  \r\nreturn;}}";
    assert_eq!(
        formatted(source),
        "// heading \r\nscript S {\r\n    fn Tick() {\r\n        /* a\r\n \t b */\r\n        Debug.Trace(\"雪 // {  }  🦊\"); // tail  \r\n        return;\r\n    }\r\n}\r\n"
    );
    assert_eq!(
        formatted("script S;\r// hello\rfn F();"),
        "script S;\r// hello\rfn F();\r"
    );
    assert_eq!(
        formatted("\r\n/* foreign\nlines */\r\nscript S{}"),
        "/* foreign\nlines */\r\nscript S {}\r\n"
    );
}

#[test]
fn unary_and_binary_operators_brackets_and_parentheses_follow_syntax_roles() {
    let source = "script S;fn Run(actor:A?,enabled:Bool){var xs:Int[]=new Int[2];xs[0]+=-(xs[1]*-2);if(!enabled||actor==none){return;}let score=actor?.Value??(xs[0] as Float);}";
    let text = formatted(source);
    assert!(text.contains("var xs: Int[] = new Int[2];"));
    assert!(text.contains("xs[0] += -(xs[1] * -2);"));
    assert!(text.contains("if (!enabled || actor == none) { return; }\n    let score = actor?.Value ?? (xs[0] as Float);"));
}

#[test]
fn loops_arrays_and_interpolations_use_distinct_delimiters() {
    let source = r#"script X;fn F(){let xs=[1,2];for(i,x)in xs.Reversed(){if x==0{continue;}Trace($"{{{i}}}  值={xs[ i ]+1}");break;}for j in ( 0 .. xs.Length ).Reversed(){xs[j]=j;}}"#;
    let text = formatted(source);
    assert!(text.contains("let xs = [1, 2];\n    for (i, x) in xs.Reversed() {"));
    assert!(text.contains("if x == 0 { continue; }"));
    assert!(text.contains("Trace($\"{{{i}}}  值={xs[i] + 1}\");\n        break;"));
    assert!(text.contains("for j in (0..xs.Length).Reversed() { xs[j] = j; }"));
    let nested = formatted(r#"script X;fn G()=>$"{ { 2 } } {if ok{ $"n={i}" }else{"-"}}";"#);
    assert!(nested.contains(r#"$"{ { 2 } } {if ok { $"n={i}" } else { "-" } }""#));
}

#[test]
fn deferred_blocks_stay_separate_from_the_tail_expression() {
    let text = formatted("script X;fn F():Int{Lock();defer{Unlock();}Read()}");
    assert!(text.contains("Lock();\n    defer { Unlock(); }\n    Read()"));
}

#[test]
fn array_patterns_preserve_the_distinction_between_rest_and_range() {
    let text = formatted(
        "script S;fn Run(){let[..,prev,last]=items else{return;};if let[a,..,b]=others{Use(a,b);}else if let x=prev{Use(x,last);}}",
    );
    assert!(text.contains("let [.., prev, last] = items else { return; };"));
    assert!(text.contains(
        "if let [a, .., b] = others { Use(a, b); } else if let x = prev { Use(x, last); }"
    ));
}

#[test]
fn constant_patterns_and_empty_implementations_preserve_their_syntax_roles() {
    let text = formatted(
        "script S;fn Clear() ;event OnInit();fn Note(){/* intentionally empty */}fn Read(){let [_, 1, ..,n]=data else return;if let[(Code),_]=data{Use(n);}match data{[Action.Lethal]|[1]=>return,[x,..,y]=>Save(x,y),_=>return}}",
    );
    assert!(text.contains("fn Clear();\nevent OnInit();"));
    assert!(text.contains("/* intentionally empty */"));
    assert!(text.contains("let [_, 1, .., n] = data else return;"));
    assert!(text.contains("if let [(Code), _] = data"));
    assert!(text.contains("[Action.Lethal] | [1] => return,"));
    assert!(text.contains("[x, .., y] => Save(x, y),"));
}

#[test]
fn variants_and_arms_start_lines_and_form_ids_are_separate_from_annotations() {
    let text = formatted(
        r#"script X;enum Kind:Int{All=-1,First=0,}flags Tags:Int{A=1,B=2}
        form Prize:Spell="X.esp"@0x951;@editor property Award:Spell?;
        fn Run(){match Read(){a|b=>amount+=1,c=>{Reset();}d=>continue,_=>return,}}
        fn Mask()=>match tags{(Tags.A|Tags.B)=>tags&Tags.A,_=>Tags.B};"#,
    );
    assert!(text.contains("enum Kind: Int {\n    All = -1,\n    First = 0,\n}\nflags Tags: Int {"));
    assert!(
        text.contains("form Prize: Spell = \"X.esp\" @ 0x951;\n@editor\nproperty Award: Spell?;")
    );
    assert!(text.contains("fn Run() {\n    match Read() {\n        a | b => amount += 1,\n        c => { Reset(); }\n        d => continue,\n        _ => return,\n    }\n}"));
    assert!(
        text.contains("match tags {\n    (Tags.A | Tags.B) => tags & Tags.A,\n    _ => Tags.B\n};")
    );
}

#[test]
fn multiline_parameters_and_deliberate_blank_lines_remain_readable() {
    let text = formatted(
        "module M;\n\n\nfn F(\n x:Int,\n y:Int\n):Int=>\n x+y;\n\n\nfn G(){/* note */return;}",
    );
    assert_eq!(
        text,
        "module M;\n\nfn F(\n    x: Int,\n    y: Int\n): Int =>\n    x + y;\n\nfn G() {\n    /* note */\n    return;\n}\n"
    );
}

#[test]
fn accessor_state_and_argument_comments_remain_in_their_own_blocks() {
    let source = "script X{property Y:Int{get=>1;private set(value){Save(\n// first\nvalue,\nready=true\n);}}state Busy{event OnInit();}}";
    let text = formatted(source);
    assert!(text.contains("property Y: Int {\n        get => 1;\n        private set(value) {"));
    assert!(text.contains("Save(\n                // first\n                value,\n                ready = true\n            );"));
    assert!(text.contains("state Busy {\n        event OnInit();\n    }"));
}

#[test]
fn partial_trees_and_unterminated_comments_never_produce_edits() {
    for invalid in [
        "script A { fn F( { return; }",
        "module M; /* missing",
        "script A; fn F()=>\"oops",
    ] {
        let error = format_reed(invalid).unwrap_err();
        assert!(matches!(error, FormatError::ReedSyntax(_)));
        assert!(
            error
                .syntax_offset()
                .is_some_and(|offset| offset <= invalid.len())
        );
    }
}
