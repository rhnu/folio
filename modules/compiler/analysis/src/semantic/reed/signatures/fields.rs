//! Instance fields and the storage backing automatic properties follow the same CK rules.
use super::{
    super::Constant, Access, Collector, Entry, HirMemberKind, MemberFact, MemberInfo, MemberKind,
    MemberNamespace, PropertyForm, SourceSpan, Type, ast, constants, insert, modifiers,
    runtime_symbol,
};

impl Collector<'_, '_> {
    pub(super) fn storage(
        &mut self,
        at: SourceSpan,
        ty: &Type,
        initializer: Option<&ast::Expr>,
    ) -> Option<Constant> {
        if self.part.fragment.kind != ast::FragmentKind::Script {
            self.facts.error(
                at,
                "reed.storage-outside-script",
                "only a script declaration can add instance storage",
            );
        }
        if initializer.is_none() && !self.world.permits_zero(ty) {
            self.facts.error(
                at,
                "reed.enum-initializer",
                "this enum has no zero member. Provide an explicit initializer",
            );
        }
        if initializer.is_none() && matches!(ty, Type::Script(_) | Type::Array(_)) {
            self.facts.error(
                at,
                "reed.uninitialized-reference",
                "a reference with no initial value must be nullable",
            );
        }
        initializer
            .and_then(|expr| constants::initializer(self.world, self.part, self.facts, expr, ty))
    }

    /// CK conditions inspect variables, including the backing variable of an Auto property.
    /// The flag does not change the runtime spelling or grant source access.
    pub(super) fn storage_flags(&mut self, member: &ast::Member, has_storage: bool) -> Vec<String> {
        if !member.modifiers.annotated("conditional") {
            return Vec::new();
        }
        let at = self.part.at(&member.name);
        if !has_storage {
            self.facts.error(
                at,
                "reed.conditional-storage",
                "@conditional requires an instance field or an automatic property",
            );
        } else if !self.script.flags.iter().any(|flag| flag == "Conditional") {
            self.facts.error(
                at,
                "reed.conditional-owner",
                "@conditional storage requires an @conditional script",
            );
        }
        vec!["Conditional".into()]
    }

    pub(super) fn field(&mut self, member: &ast::Member, binding: &ast::Binding) {
        let at = self.part.at(&member.name);
        // Saved instances refer to the storage name independently of source access.
        modifiers(
            self.part,
            &member.modifiers,
            &["private"],
            &["unmangled", "conditional"],
            self.facts,
        );
        let Some(node) = &binding.ty else {
            self.facts.error(
                at,
                "reed.type-required",
                "an instance field needs an explicit type",
            );
            return;
        };
        let ty = self.ty(node);
        let flags = self.storage_flags(member, true);
        let initial_literal = self.storage(at, &ty, binding.initializer.as_ref());
        if binding.kind == ast::BindingKind::Let && binding.initializer.is_none() {
            self.facts.error(
                at,
                "reed.initializer-required",
                "an immutable field needs an initializer",
            );
        }
        let symbol = runtime_symbol(
            self.part,
            member,
            MemberNamespace::Variable,
            Access::Private,
            None,
            None,
        );
        let entry = Entry {
            info: MemberInfo {
                name: member.name.text.clone(),
                ty: ty.clone(),
                kind: MemberKind::Variable,
                global: false,
                native: false,
                parameters: Vec::new(),
                property: PropertyForm::NotProperty,
                definition: Some(at),
            },
            symbol: symbol.clone(),
            access: Access::Private,
            read: Some(Access::Private),
            write: (binding.kind == ast::BindingKind::Var).then_some(Access::Private),
            inline: None,
            constant: None,
        };
        if insert(self.world, self.part, None, entry, self.facts) {
            self.add(
                MemberFact {
                    symbol,
                    ty,
                    kind: HirMemberKind::Variable,
                    flags,
                    initial_literal,
                    span: at,
                    parameters: Vec::new(),
                },
                None,
                false,
            );
        }
    }
}
