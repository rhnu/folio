//! Logical findings only. The codec owns invalid encodings and malformed
//! operand diagnostics, including out-of-range jumps.
use std::collections::HashSet;

use super::{Frame, Hit, Op, PexInstruction, Query, Value, text};

impl Query<'_> {
    /// Report potential execution problems as advisory, located findings.
    pub fn check(&self) -> Vec<Hit> {
        let mut hits = Vec::new();
        for frame in self.frames() {
            frame.check(&mut hits);
        }
        hits
    }
}

impl Frame<'_> {
    fn check(&self, hits: &mut Vec<Hit>) {
        let function = self.function;
        let code = &function.instructions;
        let mut names = HashSet::new();
        for id in function
            .parameters
            .iter()
            .map(|p| p.name)
            .chain(function.locals.iter().map(|local| local.name))
        {
            let name = text(self.file, id);
            if !names.insert(name.to_ascii_lowercase()) {
                hits.push(self.hit(
                    "duplicate-slot",
                    format!("duplicate frame slot {name}"),
                    None,
                ));
            }
        }
        if function.is_global && self.state.is_some_and(|name| !name.is_empty()) {
            hits.push(self.hit(
                "global-in-state",
                "global function declared in a named state",
                None,
            ));
        }
        if function.is_native {
            if !code.is_empty() {
                hits.push(self.hit(
                    "native-body",
                    "native declaration contains bytecode",
                    Some(0),
                ));
            }
            return;
        }
        let reached = reachable(code);
        if reached[code.len()]
            && !text(self.file, function.return_type_name).eq_ignore_ascii_case("None")
        {
            hits.push(self.hit(
                "missing-return",
                "non-void function can reach the exit without returning a value",
                None,
            ));
        }
        let mut pc = 0;
        while pc < code.len() {
            if !reached[pc] {
                let start = pc;
                while pc < code.len() && !reached[pc] {
                    pc += 1;
                }
                hits.push(self.hit(
                    "unreachable",
                    format!("{} unreachable instruction(s)", pc - start),
                    Some(start),
                ));
                continue;
            }
            let inst = &code[pc];
            if matches!(inst.opcode, Op::IDiv | Op::IMod)
                && inst.arguments.get(2) == Some(&Value::Integer(0))
            {
                hits.push(self.hit("zero-divisor", "literal integer divisor is zero", Some(pc)));
            }
            if inst.opcode == Op::Jmp && inst.branch_target(pc) == Some(pc) {
                hits.push(self.hit("self-jump", "unconditional jump to itself", Some(pc)));
            }
            pc += 1;
        }
    }
}

/// The legal exit position is one past the last instruction. Branch offsets
/// are relative to the instruction itself and may point backward.
fn reachable(code: &[PexInstruction]) -> Vec<bool> {
    let mut seen = vec![false; code.len() + 1];
    let mut stack = vec![0];
    while let Some(pc) = stack.pop() {
        if pc > code.len() || seen[pc] {
            continue;
        }
        seen[pc] = true;
        let Some(inst) = code.get(pc) else { continue };
        let mut fallthrough = !matches!(inst.opcode, Op::Jmp | Op::Return);
        if let Some(next) = inst.branch_target(pc) {
            let taken = match (inst.opcode, inst.arguments.first()) {
                (Op::JmpT, Some(Value::Bool(flag))) => Some(*flag),
                (Op::JmpF, Some(Value::Bool(flag))) => Some(!flag),
                _ => None,
            };
            if taken != Some(false) {
                stack.push(next);
            }
            if taken == Some(true) {
                fallthrough = false;
            }
        }
        if fallthrough {
            stack.push(pc + 1);
        }
    }
    seen
}
