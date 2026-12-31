//! A small source expression tree keeps evaluation order and grouping visible
//! while compiler temporaries are folded into their unique consumers.
use std::fmt::Write;

use super::symbols::Frame;

pub(super) type SlotId = usize;

/// Keep generated expressions below the parser's nesting limit. Longer
/// computations retain explicit locals instead of growing a recursive tree.
const MAX_FOLD_DEPTH: usize = 48;

#[derive(Debug)]
pub(super) enum Expr {
    Literal(String),
    Slot(SlotId),
    Field(String),
    Unary(&'static str, Box<Self>),
    Binary(&'static str, Box<Self>, Box<Self>),
    Cast(Box<Self>, String),
    Property(Box<Self>, String),
    Call(Box<Self>, String, Vec<Self>),
    Index(Box<Self>, Box<Self>),
    NewArray(String, i32),
}

impl Expr {
    pub fn binary(op: &'static str, left: Self, right: Self) -> Self {
        Self::Binary(op, Box::new(left), Box::new(right))
    }

    pub fn slot(&self) -> Option<SlotId> {
        if let Self::Slot(id) = self {
            Some(*id)
        } else {
            None
        }
    }

    pub fn visit_slots(&self, visit: &mut impl FnMut(SlotId)) {
        match self {
            Self::Slot(id) => visit(*id),
            Self::Unary(_, expr) | Self::Cast(expr, _) | Self::Property(expr, _) => {
                expr.visit_slots(visit);
            },
            Self::Binary(_, left, right) | Self::Index(left, right) => {
                left.visit_slots(visit);
                right.visit_slots(visit);
            },
            Self::Call(receiver, _, args) => {
                receiver.visit_slots(visit);
                for arg in args {
                    arg.visit_slots(visit);
                }
            },
            Self::Literal(_) | Self::Field(_) | Self::NewArray(..) => {},
        }
    }

    pub fn height(&self) -> usize {
        1 + match self {
            Self::Unary(_, expr) | Self::Cast(expr, _) | Self::Property(expr, _) => expr.height(),
            Self::Binary(_, lhs, rhs) | Self::Index(lhs, rhs) => lhs.height().max(rhs.height()),
            Self::Call(receiver, _, args) => receiver
                .height()
                .max(args.iter().map(Self::height).max().unwrap_or(0)),
            _ => 0,
        }
    }

    pub fn text(&self, frame: &Frame<'_>) -> String {
        let mut text = String::new();
        self.render(frame, 0, &mut text);
        text
    }

    fn precedence(&self) -> u8 {
        match self {
            Self::Binary("||", ..) => 1,
            Self::Binary("&&", ..) => 2,
            Self::Binary("==" | "!=" | "<" | "<=" | ">" | ">=", ..) => 3,
            Self::Binary("+" | "-", ..) => 4,
            Self::Binary(..) => 5,
            Self::Unary("!", inner) if matches!(inner.as_ref(), Self::Binary("==", ..)) => 3,
            Self::Unary(..) => 6,
            Self::Literal(spelling) if spelling.starts_with('-') => 6,
            Self::Cast(..) | Self::NewArray(..) => 7,
            _ => 8,
        }
    }

    fn render(&self, frame: &Frame<'_>, min_prec: u8, out: &mut String) {
        let precedence = self.precedence();
        let group = precedence < min_prec;
        if group {
            out.push('(');
        }
        match self {
            Self::Slot(index) => out.push_str(&frame.slots[*index].name),
            Self::Literal(text) | Self::Field(text) => out.push_str(text),
            Self::Unary("!", inner) if let Self::Binary("==", left, right) = inner.as_ref() => {
                left.render(frame, precedence + 1, out);
                out.push_str(" != ");
                right.render(frame, precedence + 1, out);
            },
            Self::Unary(op, inner) => {
                out.push_str(op);
                inner.render(frame, precedence + 1, out);
            },
            Self::Binary(op, left, right) => {
                // Comparisons do not chain in the same way as arithmetic. The
                // right side always needs parentheses at equal precedence.
                left.render(frame, precedence + u8::from(precedence == 3), out);
                out.push(' ');
                out.push_str(op);
                out.push(' ');
                right.render(frame, precedence + 1, out);
            },
            Self::Cast(value, ty) => {
                value.render(frame, precedence + 1, out);
                out.push_str(" As ");
                out.push_str(ty);
            },
            Self::Property(receiver, name) | Self::Call(receiver, name, _) => {
                receiver.render(frame, precedence, out);
                out.push('.');
                out.push_str(name);
                if let Self::Call(_, _, args) = self {
                    out.push('(');
                    for (i, arg) in args.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        arg.render(frame, 0, out);
                    }
                    out.push(')');
                }
            },
            Self::Index(array, index) => {
                array.render(frame, precedence, out);
                out.push('[');
                index.render(frame, 0, out);
                out.push(']');
            },
            Self::NewArray(ty, size) => {
                write!(out, "New {ty}[{size}]").expect("writing to a string cannot fail");
            },
        }
        if group {
            out.push(')');
        }
    }

    fn invokes_code(&self) -> bool {
        match self {
            Self::Call(..) | Self::Property(..) => true,
            Self::Unary(_, inner) | Self::Cast(inner, _) => inner.invokes_code(),
            Self::Binary(_, lhs, rhs) | Self::Index(lhs, rhs) => {
                lhs.invokes_code() || rhs.invokes_code()
            },
            Self::Slot(_) | Self::Field(_) | Self::Literal(_) | Self::NewArray(..) => false,
        }
    }

    /// None needs the slot's declared type for member lookup and indexing.
    /// In argument or assignment position the consumer supplies that type.
    fn replace_receiver(&mut self, slot: SlotId, producer: &mut Option<Self>) -> Inline {
        if self.slot() == Some(slot)
            && matches!(producer, Some(Self::Literal(value)) if value == "None")
        {
            return Inline::Stop;
        }
        self.replace_first(slot, producer)
    }

    /// A local holding Self has object access. Substituting Self directly
    /// could select a field instead of the requested property.
    fn replace_property_receiver(&mut self, slot: SlotId, producer: &mut Option<Self>) -> Inline {
        if self.slot() == Some(slot)
            && matches!(producer, Some(Self::Literal(value)) if value == "Self")
        {
            return Inline::Stop;
        }
        self.replace_receiver(slot, producer)
    }

    /// The producer already ran before this instruction. Inline it only if
    /// all earlier arguments are stable frame reads or literals. An accessor,
    /// array read or call may observe or mutate state, and the right side of a
    /// short-circuit expression may never run.
    fn replace_first(&mut self, slot: SlotId, producer: &mut Option<Self>) -> Inline {
        match self {
            Self::Slot(id) if *id == slot => {
                if let Some(value) = producer.take() {
                    *self = value;
                    Inline::Replaced
                } else {
                    Inline::Stop
                }
            },
            Self::Slot(_) | Self::Literal(_) => Inline::Skip,
            Self::Field(_) | Self::NewArray(..) => Inline::Stop,
            Self::Property(receiver, _) => {
                receiver.replace_property_receiver(slot, producer).or_stop()
            },
            Self::Unary(_, inner) | Self::Cast(inner, _) => {
                inner.replace_first(slot, producer).or_stop()
            },
            Self::Binary(op, lhs, rhs) => match lhs.replace_first(slot, producer) {
                Inline::Skip if !matches!(*op, "&&" | "||") => {
                    rhs.replace_first(slot, producer).or_stop()
                },
                result => result.or_stop(),
            },
            // Keep computed array indices in locals. The original Skyrim
            // compiler can miscompile a nested Find call in this position.
            Self::Index(array, _) => array.replace_receiver(slot, producer).or_stop(),
            Self::Call(receiver, _, args) => {
                match receiver.replace_receiver(slot, producer) {
                    Inline::Skip => {},
                    result => return result,
                }
                for expr in args {
                    match expr.replace_first(slot, producer) {
                        Inline::Skip => {},
                        result => return result,
                    }
                }
                Inline::Stop
            },
        }
    }
}

#[derive(PartialEq)]
enum Inline {
    Replaced,
    Skip,
    Stop,
}

impl Inline {
    fn or_stop(self) -> Self { if self == Self::Skip { Self::Stop } else { self } }
}

/// A conditional test remains a statement until expression recovery is
/// complete. Its two successor IDs live in the control-flow graph.
#[derive(Debug)]
pub(super) enum Action {
    Assign(Expr, Expr),
    Evaluate(Expr),
    Test(Expr),
    Return(Option<Expr>),
}

impl Action {
    pub fn destination(&self) -> Option<SlotId> {
        match self {
            Self::Assign(lhs, _) => lhs.slot(),
            _ => None,
        }
    }

    pub fn visit_inputs(&self, visit: &mut impl FnMut(SlotId)) {
        match self {
            Self::Assign(lhs, rhs) => {
                if lhs.slot().is_none() {
                    lhs.visit_slots(visit);
                }
                rhs.visit_slots(visit);
            },
            Self::Evaluate(expr) | Self::Test(expr) | Self::Return(Some(expr)) => {
                expr.visit_slots(visit);
            },
            Self::Return(None) => {},
        }
    }

    /// The caller has already proved that the produced value is read once.
    pub fn fold(&mut self, id: SlotId, producer: Expr) -> Result<(), Expr> {
        // CK can read a bare field only at the final opcode. If a source
        // compiler captured it before a later call, keep that snapshot.
        if matches!(producer, Expr::Field(_)) {
            let calls = match self {
                Self::Assign(lhs, rhs) => lhs.invokes_code() || rhs.invokes_code(),
                Self::Evaluate(value) | Self::Test(value) | Self::Return(Some(value)) => {
                    value.invokes_code()
                },
                Self::Return(None) => false,
            };
            if calls {
                return Err(producer);
            }
        }
        let upper = match self {
            Self::Assign(lhs, rhs) => lhs.height().max(rhs.height()),
            Self::Evaluate(expr) | Self::Test(expr) | Self::Return(Some(expr)) => expr.height(),
            Self::Return(None) => return Err(producer),
        };
        if upper + producer.height() > MAX_FOLD_DEPTH {
            return Err(producer);
        }
        let mut value = Some(producer);
        match self {
            Self::Assign(lhs, rhs) => {
                // A property/array store evaluates its address before its value.
                let address = match lhs {
                    Expr::Index(array, _) => array.replace_receiver(id, &mut value).or_stop(),
                    Expr::Property(receiver, _) => {
                        receiver.replace_property_receiver(id, &mut value)
                    },
                    _ => Inline::Skip,
                };
                if address == Inline::Skip {
                    rhs.replace_first(id, &mut value);
                }
            },
            Self::Evaluate(expr) | Self::Test(expr) | Self::Return(Some(expr)) => {
                expr.replace_first(id, &mut value);
            },
            Self::Return(None) => {},
        }
        match value {
            Some(unused) => Err(unused),
            None => Ok(()),
        }
    }

    pub fn text(&self, frame: &Frame<'_>) -> String {
        match self {
            Self::Assign(lhs, rhs) => format!("{} = {}", lhs.text(frame), rhs.text(frame)),
            Self::Evaluate(expr) | Self::Test(expr) => expr.text(frame),
            Self::Return(Some(expr)) => format!("Return {}", expr.text(frame)),
            Self::Return(None) => String::from("Return"),
        }
    }
}

#[derive(Debug)]
pub(super) struct Statement {
    pub action: Action,
    pub pcs: Vec<usize>,
}

impl Statement {
    pub fn new(pc: usize, action: Action) -> Self {
        Self {
            action,
            pcs: vec![pc],
        }
    }
}
