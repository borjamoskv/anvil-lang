use super::*;

pub(super) type Maps<'ctx> = HashMap<String, MapValue<'ctx>>;

#[derive(Clone)]
pub(super) struct MapValue<'ctx> {
    pub data: Array<'ctx>,
    pub ty: Type,
}

// Only equality is observable on sequences. Symbolic inputs and reads
// remain unconstrained and may equal any interned literal, including empty.
fn atom_bits(ty: &Type) -> Option<u32> {
    if ty.is_sequence() && ty.is_map_atom() {
        Some(SOLVER_BV_WIDTH)
    } else {
        ty.word_bits()
    }
}

impl<'ctx> MapValue<'ctx> {
    pub fn new(ctx: &'ctx Context, ty: &Type, empty: bool) -> Result<Self, String> {
        let (keys, leaf) = ty.map_parts();
        let width = keys
            .iter()
            .try_fold(0u32, |n, k| n.checked_add(atom_bits(k)?))
            .filter(|n| *n > 0)
            .ok_or("Expected scalar or sequence map keys")?;
        let bits = atom_bits(leaf).ok_or("Expected a scalar or sequence map value")?;
        let domain = Sort::bitvector(ctx, width);
        let data = if empty {
            Array::const_array(ctx, &domain, &BV::from_u64(ctx, 0, bits))
        } else {
            Array::fresh_const(ctx, "map", &domain, &Sort::bitvector(ctx, bits))
        };
        Ok(Self {
            data,
            ty: ty.clone(),
        })
    }

    // Concatenation is injective for a fixed sequence of key widths.
    pub fn key(&self, indices: Vec<BV<'ctx>>) -> Option<BV<'ctx>> {
        let (keys, _) = self.ty.map_parts();
        if indices.len() != keys.len() {
            return None;
        }
        keys.iter()
            .zip(indices)
            .map(|(ty, v)| v.extract(atom_bits(ty).unwrap() - 1, 0))
            .reduce(|a, b| a.concat(&b))
    }

    pub fn read(&self, key: &BV<'ctx>) -> Option<BV<'ctx>> {
        let x = self.data.select(key).as_bv()?;
        let n = SOLVER_BV_WIDTH - x.get_size();
        Some(if n == 0 {
            x
        } else if type_is_signed(self.ty.map_parts().1) {
            x.sign_ext(n)
        } else {
            x.zero_ext(n)
        })
    }

    pub fn store(&mut self, key: &BV<'ctx>, v: &BV<'ctx>) {
        let bits = atom_bits(self.ty.map_parts().1).unwrap();
        self.data = self.data.store(key, &v.extract(bits - 1, 0));
    }
}

pub(super) fn initial<'ctx>(
    ctx: &'ctx Context,
    types: &HashMap<String, Type>,
) -> Result<Maps<'ctx>, String> {
    types
        .iter()
        .filter(|(_, t)| matches!(t, Type::Map(_, _)))
        .map(|(n, t)| Ok((n.clone(), MapValue::new(ctx, t, false)?)))
        .collect()
}

pub(super) fn nonzero<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    path: &Bool<'ctx>,
    value: &BV<'ctx>,
) -> Result<(), String> {
    if value.as_u64().is_some_and(|v| v != 0) {
        return Ok(());
    }
    solver.push();
    solver.assert(path);
    solver.assert(&value._eq(&BV::from_u64(ctx, 0, value.get_size())));
    let verdict = solver.check();
    solver.pop(1);
    if verdict != SatResult::Unsat {
        return Err("Cannot prove nonzero divisor".into());
    }
    Ok(())
}

pub(super) fn write<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    state: &mut BodyEncoding<'ctx>,
    calls: &mut Calls<'_>,
    object: &str,
    indices: &[Expr],
    op: &AssignOp,
    value: &Expr,
) -> Result<(), String> {
    let mut keys = Vec::new();
    for mut key in indices.iter().cloned() {
        calls.lower(ctx, solver, &mut key, state)?;
        keys.push(
            expr_to_z3(ctx, &key, &state.current_vars, &state.signed_vars)
                .ok_or("Cannot encode map key")?,
        );
    }
    let rhs = expr_to_z3(ctx, value, &state.current_vars, &state.signed_vars)
        .ok_or("Cannot encode map value")?;
    let map = state.maps.get_mut(object).ok_or("Unknown map")?;
    let key = map.key(keys).ok_or("Invalid map key")?;
    let x = map.read(&key).ok_or("Invalid map value")?;
    let ty = map.ty.map_parts().1;
    let signed = type_is_signed(ty);
    if matches!(op, AssignOp::DivAssign | AssignOp::ModAssign) {
        nonzero(ctx, solver, &state.path, &rhs)?;
    }
    let v = match op {
        AssignOp::Assign => rhs,
        AssignOp::AddAssign => x.bvadd(&rhs),
        AssignOp::SubAssign => x.bvsub(&rhs),
        AssignOp::MulAssign => x.bvmul(&rhs),
        AssignOp::DivAssign if signed => x.bvsdiv(&rhs),
        AssignOp::DivAssign => x.bvudiv(&rhs),
        AssignOp::ModAssign if signed => x.bvsrem(&rhs),
        AssignOp::ModAssign => x.bvurem(&rhs),
        AssignOp::BitAndAssign => x.bvand(&rhs),
        AssignOp::BitOrAssign => x.bvor(&rhs),
        AssignOp::BitXorAssign => x.bvxor(&rhs),
        AssignOp::ShlAssign => x.bvshl(&rhs),
        AssignOp::ShrAssign if signed => x.bvashr(&rhs),
        AssignOp::ShrAssign => x.bvlshr(&rhs),
    };
    map.store(&key, &v);
    Ok(())
}

// A call inside a loop can modify its caller's map without an indexed
// assignment in the loop itself. Include those bindings in loop havoc.
pub(super) fn collect_call_writes(block: &Block, calls: &Calls<'_>, names: &mut HashSet<String>) {
    fn visit(e: &Expr, env: &TypeEnv, names: &mut HashSet<String>) {
        match e {
            Expr::ArrayLit(xs) => {
                for x in xs {
                    visit(x, env, names);
                }
            }
            Expr::FnCall { name, args } => {
                if let Some(f) = env.functions.get(name) {
                    for (arg, param) in args.iter().zip(&f.params) {
                        if param.is_mut && matches!(param.ty, Type::Map(_, _)) {
                            if let Expr::Ident(n) = arg {
                                names.insert(n.clone());
                            }
                        }
                    }
                }
                for arg in args {
                    visit(arg, env, names);
                }
            }
            Expr::Index {
                object: left,
                index: right,
            }
            | Expr::BinOp { left, right, .. } => {
                visit(left, env, names);
                visit(right, env, names);
            }
            Expr::UnaryOp { operand, .. } => visit(operand, env, names),
            _ => {}
        }
    }
    for stmt in &block.stmts {
        match stmt {
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                visit(condition, calls.env, names);
                collect_call_writes(then_block, calls, names);
                if let Some(b) = else_block {
                    collect_call_writes(b, calls, names);
                }
            }
            Stmt::While {
                condition, body, ..
            } => {
                visit(condition, calls.env, names);
                collect_call_writes(body, calls, names);
            }
            Stmt::Assign { target, value, .. } => {
                if let LValue::Index { indices, .. } = target {
                    for i in indices {
                        visit(i, calls.env, names);
                    }
                }
                visit(value, calls.env, names);
            }
            Stmt::Let { value, .. }
            | Stmt::Expr(value)
            | Stmt::Return(Some(value))
            | Stmt::Assert {
                condition: value, ..
            }
            | Stmt::Ghost { value, .. } => visit(value, calls.env, names),
            _ => {}
        }
    }
}
