use super::*;
use std::collections::HashMap;

#[derive(Clone)]
pub(super) struct Scope<'a> {
    env: &'a TypeEnv,
    pub state: HashSet<String>,
    pub vars: HashMap<String, Type>,
    pub ret: Option<Type>,
    borrowed: HashSet<String>,
}

impl<'a> Scope<'a> {
    pub fn new(
        env: &'a TypeEnv,
        f: &FnDef,
        c: Option<&ContractDef>,
        state: HashSet<String>,
    ) -> Self {
        let mut vars: HashMap<_, _> = env
            .constants
            .iter()
            .map(|(n, v)| (n.clone(), v.ty.clone()))
            .collect();
        if let Some(c) = c {
            vars.extend(c.state_vars.iter().map(|v| (v.name.clone(), v.ty.clone())));
        }
        vars.extend(f.params.iter().map(|p| (p.name.clone(), p.ty.clone())));
        let borrowed = f
            .params
            .iter()
            .filter(|p| matches!(p.ty, Type::Map(_, _)))
            .map(|p| p.name.clone())
            .collect();
        Self {
            env,
            state,
            vars,
            ret: f.return_type.clone(),
            borrowed,
        }
    }

    pub fn infer(&self, e: &Expr) -> Option<Type> {
        crate::engine::llvm_ir::infer_expr_type_llvm(e, &self.vars, self.env)
    }

    fn coerce(&self, s: String, e: &Expr, expected: Option<&Type>) -> String {
        let Some(t) = expected else { return s };
        let Some(from) = self.infer(e) else { return s };
        if *t == Type::U256 && from != Type::U256 {
            return format!("U256::from(({s}) as u128)");
        }
        if matches!(e, Expr::Index { .. } | Expr::Ident(_) | Expr::FnCall { .. })
            && from != *t
            && t.word_bits() > from.word_bits()
            && from.word_bits().is_some()
            && *t != Type::Bool
        {
            return format!("(({s}) as {})", gen_type(t));
        }
        s
    }

    fn array_element(&self, e: &Expr, ty: &Type) -> String {
        if let Expr::UnaryOp { op, operand } = e {
            let a = self.array_element(operand, ty);
            return match op {
                UnaryOp::Neg => format!("({a}).wrapping_neg()"),
                UnaryOp::Not => format!("!({a})"),
            };
        }
        if let Expr::BinOp { left, op, right } = e {
            let types =
                crate::core::typechecker::array_operation(left, op, right, &|x| self.infer(x))
                    .expect("checked array operation");
            let a = self.array_element(left, &types.left);
            let b = self.array_element(right, &types.right);
            if matches!(op, BinOp::Shl | BinOp::Shr) {
                let symbol = gen_bin_op(op);
                if types.left == Type::U256 {
                    let count = if types.right == Type::U256 {
                        b
                    } else {
                        format!("U256::from(({b}) as u128)")
                    };
                    return format!("({a} {symbol} {count})");
                }
                let bits = types.left.word_bits().unwrap();
                let (large, count) = if types.right == Type::U256 {
                    (format!("n >= U256::from({bits}u128)"), "n.0[0] as u32")
                } else {
                    (format!("(n as u128) >= {bits}"), "n as u32")
                };
                let fallback = if *op == BinOp::Shr
                    && matches!(
                        types.left,
                        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
                    ) {
                    "if x < 0 { -1 } else { 0 }"
                } else {
                    "0"
                };
                // Evaluate both operands once even when the count exceeds the width.
                return format!(
                    "(match ({a},{b}) {{(x,n)=> if {large} {{ {fallback} }} else {{ x {symbol} ({count}) }} }})"
                );
            }
            if types.left != Type::U256 {
                let method = match op {
                    BinOp::Add => Some("wrapping_add"),
                    BinOp::Sub => Some("wrapping_sub"),
                    BinOp::Mul => Some("wrapping_mul"),
                    BinOp::Div => Some("wrapping_div"),
                    BinOp::Mod => Some("wrapping_rem"),
                    _ => None,
                };
                if let Some(method) = method {
                    return format!("({a}).{method}({b})");
                }
            }
            return format!("({a} {} {b})", gen_bin_op(op));
        }
        if matches!(e, Expr::IntLit(_) | Expr::BigIntLit(_)) && *ty != Type::U256 {
            return format!("({}{})", self.expr(e, Some(ty)), gen_type(ty));
        }
        self.expr(e, Some(ty))
    }

    pub fn expr(&self, e: &Expr, expected: Option<&Type>) -> String {
        match e {
            Expr::IntLit(n) if expected == Some(&Type::U256) => wide::literal(&n.to_string()),
            Expr::IntLit(n) => n.to_string(),
            Expr::BigIntLit(n) if expected == Some(&Type::U128) => n.clone(),
            Expr::BigIntLit(n) => wide::literal(n),
            Expr::BoolLit(b) => b.to_string(),
            Expr::FloatLit(f) => f.to_string(),
            Expr::StringLit(s) => format!("String::from({s:?})"),
            Expr::ArrayLit(xs) => {
                let ty = expected
                    .cloned()
                    .or_else(|| self.infer(e))
                    .expect("typed array literal");
                let Type::Array(inner) = ty else {
                    unreachable!("checked array type")
                };
                let elements = xs
                    .iter()
                    .map(|x| self.array_element(x, &inner))
                    .collect::<Vec<_>>()
                    .join(", ");
                if xs.is_empty() {
                    format!("Vec::<{}>::new()", gen_type(&inner))
                } else {
                    format!("vec![{elements}]")
                }
            }
            Expr::HexLit(h) => h.clone(),
            Expr::AddressLit(a) => {
                let bytes = a.as_bytes()[2..]
                    .chunks_exact(2)
                    .map(|p| format!("0x{}{}", p[0] as char, p[1] as char))
                    .collect::<Vec<_>>();
                format!("[{}]", bytes.join(","))
            }
            Expr::Ident(n) if self.vars.get(n).is_some_and(Type::is_sequence) => {
                format!("{}.clone()", rust_binding(n, &self.state))
            }
            Expr::Ident(n) => self.coerce(rust_binding(n, &self.state), e, expected),
            Expr::BinOp { left, op, right } => {
                let ty = if matches!(left.as_ref(), Expr::ArrayLit(_))
                    || matches!(right.as_ref(), Expr::ArrayLit(_))
                {
                    crate::core::typechecker::array_comparison_type(
                        left,
                        right,
                        self.infer(left),
                        self.infer(right),
                    )
                } else if matches!(op, BinOp::And | BinOp::Or) {
                    Some(Type::Bool)
                } else if self.infer(left) == Some(Type::U256)
                    || self.infer(right) == Some(Type::U256)
                {
                    Some(Type::U256)
                } else if expected == Some(&Type::Bool) {
                    None
                } else {
                    expected.cloned()
                };
                let a = self.expr(left, ty.as_ref());
                let b = self.expr(right, ty.as_ref());
                format!("({a} {} {b})", gen_bin_op(op))
            }
            Expr::UnaryOp { op, operand } => {
                format!("{}{}", gen_unary_op(op), self.expr(operand, expected))
            }
            Expr::FnCall { name, args } => {
                if e.empty_map() && matches!(expected, Some(Type::Map(_, _))) {
                    return "HashMap::new()".into();
                }
                let f = &self.env.functions[name];
                let args = args
                    .iter()
                    .zip(&f.params)
                    .map(|(a, p)| {
                        if let (Expr::Ident(n), Type::Map(_, _)) = (a, &p.ty) {
                            let var = rust_binding(n, &self.state);
                            if self.borrowed.contains(n) {
                                return var;
                            }
                            return format!("&{}{var}", if p.is_mut { "mut " } else { "" });
                        }
                        self.expr(a, Some(&p.ty))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                self.coerce(format!("{name}({args})"), e, expected)
            }
            Expr::Index { .. } => {
                let (name, indices) = e.map_path().unwrap();
                let (keys, leaf) = self.vars[name].map_parts();
                let mut s = rust_binding(name, &self.state);
                for (i, (idx, k)) in indices.iter().zip(keys).enumerate() {
                    let key = self.expr(idx, Some(k));
                    if i == 0 {
                        s.push_str(&format!(".get(&{key})"))
                    } else {
                        s.push_str(&format!(".and_then(|__level| __level.get(&{key}))"))
                    }
                }
                let copy = if leaf.is_sequence() {
                    "cloned"
                } else {
                    "copied"
                };
                self.coerce(format!("{s}.{copy}().unwrap_or_default()"), e, expected)
            }
            Expr::FieldAccess { object, field } => format!("{}.{field}", self.expr(object, None)),
            Expr::MethodCall {
                object,
                method,
                args,
            } => format!(
                "{}.{method}({})",
                self.expr(object, None),
                args.iter()
                    .map(|a| self.expr(a, None))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Expr::Alloc { arena, value } => format!(
                "{}.alloc({})",
                self.expr(arena, None),
                self.expr(value, None)
            ),
            Expr::Block(b) => format!("{{ {} }}", gen_block(b, 0, self)),
            Expr::If {
                condition,
                then_block,
                else_block,
            } => {
                let mut s = format!(
                    "if {} {{ {} }}",
                    self.expr(condition, Some(&Type::Bool)),
                    gen_block(then_block, 0, self)
                );
                if let Some(b) = else_block {
                    s.push_str(&format!(" else {{ {} }}", gen_block(b, 0, self)))
                }
                s
            }
        }
    }

    pub fn map_write(&self, object: &str, indices: &[Expr], op: &AssignOp, value: &Expr) -> String {
        let (keys, leaf) = self.vars[object].map_parts();
        let mut temp = "__anvil_write".to_string();
        while self.vars.contains_key(&temp) {
            temp.push('_')
        }
        // Evaluate each operand exactly once, before taking a mutable borrow.
        let mut args = vec![self.expr(value, Some(leaf))];
        args.extend(indices.iter().zip(keys).map(|(i, k)| self.expr(i, Some(k))));
        let mut slot = rust_binding(object, &self.state);
        for i in 1..args.len() {
            slot.push_str(&format!(".entry({temp}.{i}).or_default()"));
        }
        let rhs = format!("{temp}.0");
        let body = match (op, leaf) {
            (AssignOp::Assign, _) => format!("*slot = {rhs}"),
            (_, Type::U256) => format!("*slot {} {rhs}", gen_assign_op(op)),
            (AssignOp::AddAssign, _) => format!("*slot = slot.wrapping_add({rhs})"),
            (AssignOp::SubAssign, _) => format!("*slot = slot.wrapping_sub({rhs})"),
            (AssignOp::MulAssign, _) => format!("*slot = slot.wrapping_mul({rhs})"),
            (AssignOp::DivAssign, _) => format!("*slot = slot.wrapping_div({rhs})"),
            (AssignOp::ModAssign, _) => format!("*slot = slot.wrapping_rem({rhs})"),
            (AssignOp::ShlAssign | AssignOp::ShrAssign, _) => {
                let right = *op == AssignOp::ShrAssign;
                let other = if right
                    && matches!(
                        leaf,
                        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
                    ) {
                    "if *slot<0 {-1} else {0}"
                } else {
                    "0"
                };
                format!(
                    "*slot = if ({rhs} as u128) < {} {{ *slot {} {rhs} }} else {{ {other} }}",
                    leaf.word_bits().unwrap(),
                    if right { ">>" } else { "<<" }
                )
            }
            _ => format!("*slot {} {rhs}", gen_assign_op(op)),
        };
        format!(
            "{{ let {temp} = ({}); let slot = {slot}; {body}; }}\n",
            args.join(", ")
        )
    }
}
