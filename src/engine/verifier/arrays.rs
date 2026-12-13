use super::*;

#[derive(Clone, Copy)]
pub(super) struct Bindings<'a> {
    pub solver: &'a Solver,
    pub types: &'a HashMap<String, Type>,
    pub calls: &'a Calls<'a>,
    pub guard: Option<&'a Bool>,
}

impl<'a> Bindings<'a> {
    pub fn new(solver: &'a Solver, types: &'a HashMap<String, Type>, calls: &'a Calls<'a>) -> Self {
        Self {
            solver,
            types,
            calls,
            guard: None,
        }
    }
    pub fn guarded(self, guard: &'a Bool) -> Self {
        Self {
            guard: Some(guard),
            ..self
        }
    }
}

pub(super) fn uses_post(e: &Expr) -> bool {
    match e {
        Expr::Ident(n) => n.ends_with('\''),
        Expr::ArrayLit(xs) => xs.iter().any(uses_post),
        Expr::UnaryOp { operand, .. } => uses_post(operand),
        Expr::BinOp { left, right, .. }
        | Expr::Index {
            object: left,
            index: right,
        } => uses_post(left) || uses_post(right),
        Expr::FnCall { args, .. } => args.iter().any(uses_post),
        _ => false,
    }
}

// Use a separate symbol namespace from ANVIL functions. Only instantiate
// length and projections at terms encountered in this verification. A global
// injection of arbitrary tuples into a finite bitvector would be inconsistent.
fn symbol(name: String, args: &[BV]) -> Option<BV> {
    let sort = Sort::bitvector(SOLVER_BV_WIDTH);
    let f = FuncDecl::new(name, &vec![&sort; args.len()], &sort);
    let args: Vec<_> = args.iter().map(|x| x as &dyn Ast).collect();
    f.apply(&args).as_bv()
}

fn construct(solver: &Solver, values: &[BV]) -> Option<BV> {
    let zero = BV::from_u64(0, SOLVER_BV_WIDTH);
    if values.is_empty() {
        return Some(zero);
    }
    let n = values.len();
    let result = symbol(format!("$array.make.{n}"), values)?;
    let len = symbol("$array.len".into(), std::slice::from_ref(&result))?;
    solver.assert(&result.eq(&zero).not());
    solver.assert(&len.eq(&BV::from_u64(n as u64, SOLVER_BV_WIDTH)));
    for (i, x) in values.iter().enumerate() {
        let v = symbol(format!("$array.at.{i}"), std::slice::from_ref(&result))?;
        solver.assert(&v.eq(x));
    }
    Some(result)
}

pub(super) struct Values<'a> {
    pub bindings: Bindings<'a>,
    pub pre: &'a HashMap<String, BV>,
    pub post: &'a HashMap<String, BV>,
    pub signed: &'a HashSet<String>,
    pub maps: (&'a Maps, &'a Maps),
}

impl<'a> Values<'a> {
    pub fn current(solver: &'a Solver, state: &'a BodyEncoding, calls: &'a Calls<'a>) -> Self {
        Self {
            bindings: Bindings::new(solver, &state.var_types, calls),
            pre: &state.current_vars,
            post: &state.current_vars,
            signed: &state.signed_vars,
            maps: (&state.maps, &state.maps),
        }
    }

    fn infer(&self, e: &Expr) -> Option<Type> {
        match e {
            Expr::Ident(n) => self.bindings.types.get(n.trim_end_matches('\'')).cloned(),
            Expr::FnCall { name, .. } => self
                .bindings
                .calls
                .env
                .functions
                .get(name)?
                .return_type
                .clone(),
            Expr::Index { .. } => {
                let (name, _) = e.map_path()?;
                Some(
                    self.bindings
                        .types
                        .get(name.trim_end_matches('\''))?
                        .map_parts()
                        .1
                        .clone(),
                )
            }
            _ => None,
        }
    }

    // A logical expression can observe a map snapshot, never change it.
    // Bind evaluated arguments to a private caller and use the same local
    // function bodies, guards and precondition checks as executable code.
    fn specification_call(&self, name: &str, args: &[Expr], path: &Bool) -> Option<BV> {
        let mut calls = self.bindings.calls.clone();
        let f = calls.env.functions.get(name)?;
        if args.len() != f.params.len() {
            return None;
        }
        let mut frame = BodyEncoding::new(
            true,
            HashMap::new(),
            HashMap::new(),
            HashSet::new(),
            calls.struct_sizes.clone(),
        );
        frame.path = path.clone();
        let mut actuals = Vec::new();
        for (i, (arg, param)) in args.iter().zip(&f.params).enumerate() {
            let id = format!("$arg.{i}");
            if matches!(param.ty, Type::Map(..)) {
                if param.is_mut {
                    return None;
                }
                let Expr::Ident(n) = arg else {
                    return None;
                };
                let snapshot = match n.strip_suffix('\'') {
                    Some(post) => self.maps.1.get(post)?,
                    None => self.maps.0.get(n)?,
                };
                frame.maps.insert(id.clone(), snapshot.clone());
            } else {
                frame
                    .current_vars
                    .insert(id.clone(), self.encode(arg, path)?);
            }
            actuals.push(Expr::Ident(id));
        }
        let mut call = Expr::FnCall {
            name: name.to_string(),
            args: actuals,
        };
        calls
            .lower(self.bindings.solver, &mut call, &mut frame)
            .ok()?;
        let Expr::Ident(result) = call else {
            return None;
        };
        frame.current_vars.remove(&result)
    }

    pub fn encode(&self, e: &Expr, path: &Bool) -> Option<BV> {
        let solver = self.bindings.solver;
        let zero = BV::from_u64(0, SOLVER_BV_WIDTH);
        let one = BV::from_u64(1, SOLVER_BV_WIDTH);
        match e {
            Expr::FnCall { name, args } => self.specification_call(name, args, path),
            Expr::ArrayLit(xs) => {
                let values = xs
                    .iter()
                    .map(|x| self.encode(x, path))
                    .collect::<Option<Vec<_>>>()?;
                construct(solver, &values)
            }
            Expr::Ident(n) => match n.strip_suffix('\'') {
                Some(name) => self.post.get(name).cloned(),
                None => self.pre.get(n).cloned(),
            },
            Expr::Index { .. } => {
                let (name, indices) = e.map_path()?;
                let map = match name.strip_suffix('\'') {
                    Some(post) => self.maps.1.get(post)?,
                    None => self.maps.0.get(name)?,
                };
                let keys = indices
                    .into_iter()
                    .map(|k| self.encode(k, path))
                    .collect::<Option<Vec<_>>>()?;
                map.read(&map.key(keys)?)
            }
            Expr::UnaryOp { op, operand } => {
                let value = self.encode(operand, path)?;
                match op {
                    UnaryOp::Not => Some(value.bvxor(&one)),
                    UnaryOp::Neg => {
                        let ty =
                            crate::core::typechecker::array_element_type(e, &|x| self.infer(x))?;
                        normalize(&ty, value.bvneg())
                    }
                }
            }
            Expr::BinOp { left, op, right } => {
                let types =
                    crate::core::typechecker::array_operation(left, op, right, &|x| self.infer(x))?;
                let a = self.encode(left, path)?;
                if matches!(op, BinOp::And | BinOp::Or) {
                    let evaluate = a.eq(if *op == BinOp::And { &one } else { &zero });
                    let b = self.encode(right, &Bool::and(&[path, &evaluate]))?;
                    return Some(evaluate.ite(&b, &a));
                }
                let b = self.encode(right, path)?;
                let signed = type_is_signed(&types.left);
                let value = match op {
                    BinOp::Add => a.bvadd(&b),
                    BinOp::Sub => a.bvsub(&b),
                    BinOp::Mul => a.bvmul(&b),
                    BinOp::BitAnd => a.bvand(&b),
                    BinOp::BitOr => a.bvor(&b),
                    BinOp::BitXor => a.bvxor(&b),
                    BinOp::Shl => a.bvshl(&b),
                    BinOp::Shr if signed => a.bvashr(&b),
                    BinOp::Shr => a.bvlshr(&b),
                    BinOp::Div | BinOp::Mod => {
                        // The divisor may have wrapped to zero in a subexpression.
                        // Prove the guard before asking Z3 for a quotient or remainder.
                        maps::nonzero(solver, path, &b).ok()?;
                        let top = types.left.word_bits()? - 1;
                        let a = a.extract(top, 0);
                        let b = b.extract(top, 0);
                        match (op, signed) {
                            (BinOp::Div, true) => a.bvsdiv(&b),
                            (BinOp::Div, false) => a.bvudiv(&b),
                            (_, true) => a.bvsrem(&b),
                            (_, false) => a.bvurem(&b),
                        }
                    }
                    BinOp::Eq | BinOp::Neq | BinOp::Lt | BinOp::Gt | BinOp::Lte | BinOp::Gte => {
                        return Some(compare_expr_bv(&a, op, &b, signed).ite(&one, &zero));
                    }
                    BinOp::And | BinOp::Or => unreachable!("short circuit"),
                };
                normalize(&types.result, value)
            }
            _ if e.is_sequence_literal() => expr_to_z3(e, self.pre, self.signed),
            _ => None,
        }
    }
}

fn normalize(ty: &Type, value: BV) -> Option<BV> {
    let bits = ty.word_bits()?;
    if bits == SOLVER_BV_WIDTH {
        return Some(value);
    }
    let low = value.extract(bits - 1, 0);
    Some(if type_is_signed(ty) {
        low.sign_ext(SOLVER_BV_WIDTH - bits)
    } else {
        low.zero_ext(SOLVER_BV_WIDTH - bits)
    })
}
