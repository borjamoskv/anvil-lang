use super::*;

/// Each local call has its own parameter bindings. Only its returned value
/// crosses the frame boundary. Unresolved symbols keep their proof-only meaning.
#[derive(Clone)]
pub(super) struct Calls<'a> {
    pub(super) env: &'a TypeEnv,
    stack: Vec<String>,
    pub(super) struct_sizes: &'a HashMap<String, usize>,
    // All nested calls, including ones from specifications, share a budget.
    expanded: &'a std::cell::Cell<usize>,
}

impl<'a> Calls<'a> {
    pub(super) fn new(
        env: &'a TypeEnv,
        struct_sizes: &'a HashMap<String, usize>,
        expanded: &'a std::cell::Cell<usize>,
    ) -> Self {
        Self {
            env,
            stack: Vec::new(),
            struct_sizes,
            expanded,
        }
    }

    // Keep typed arithmetic intact until the array encoder has applied
    // element-width wrapping. Only lower effectful subexpressions here.
    fn lower_element<'ctx>(
        &mut self,
        ctx: &'ctx Context,
        solver: &Solver<'ctx>,
        expr: &mut Expr,
        state: &mut BodyEncoding<'ctx>,
    ) -> Result<(), String> {
        match expr {
            Expr::ArrayLit(elements) => {
                for e in elements {
                    self.lower_element(ctx, solver, e, state)?;
                }
                Ok(())
            }
            Expr::UnaryOp { operand, .. } => self.lower_element(ctx, solver, operand, state),
            Expr::BinOp { left, op, right } => {
                self.lower_element(ctx, solver, left, state)?;
                if matches!(op, BinOp::And | BinOp::Or) && needs_lowering(right) {
                    let lhs = arrays::Values::current(ctx, solver, state, self)
                        .encode(left, &state.path)
                        .ok_or("Cannot encode array condition")?;
                    let guard = lhs._eq(&BV::from_u64(
                        ctx,
                        u64::from(*op == BinOp::And),
                        SOLVER_BV_WIDTH,
                    ));
                    let old = state.path.clone();
                    state.path = Bool::and(ctx, &[&old, &guard]);
                    let result = self.lower_element(ctx, solver, right, state);
                    state.path = old;
                    result
                } else {
                    self.lower_element(ctx, solver, right, state)
                }
            }
            _ => self.lower(ctx, solver, expr, state),
        }
    }

    pub(super) fn lower<'ctx>(
        &mut self,
        ctx: &'ctx Context,
        solver: &Solver<'ctx>,
        expr: &mut Expr,
        state: &mut BodyEncoding<'ctx>,
    ) -> Result<(), String> {
        match expr {
            Expr::BinOp { left, op, right } => {
                self.lower(ctx, solver, left, state)?;
                if matches!(op, BinOp::And | BinOp::Or) && needs_lowering(right) {
                    let lhs = condition_to_z3(ctx, left, &state.current_vars, &state.signed_vars)
                        .ok_or("Cannot model the left operand of a short-circuit call")?;
                    let guard = if *op == BinOp::And { lhs } else { lhs.not() };
                    let previous = state.path.clone();
                    state.path = Bool::and(ctx, &[&previous, &guard]);
                    let result = self.lower(ctx, solver, right, state);
                    state.path = previous;
                    result?;
                } else {
                    self.lower(ctx, solver, right, state)?;
                }
                if matches!(op, BinOp::Div | BinOp::Mod)
                    && (state.wide_return
                        || state.var_types.values().any(|t| *t == Type::U256)
                        || !state.maps.is_empty())
                {
                    let rhs = expr_to_z3(ctx, right, &state.current_vars, &state.signed_vars)
                        .ok_or("Unknown divisor")?;
                    maps::nonzero(ctx, solver, &state.path, &rhs)?;
                }
            }
            Expr::ArrayLit(_) => {
                self.lower_element(ctx, solver, expr, state)?;
                let ty = infer_expr_type_for_verifier(expr, &state.var_types)
                    .ok_or("Unknown array element type")?;
                let value = arrays::Values::current(ctx, solver, state, self)
                    .encode(expr, &state.path)
                    .ok_or("Cannot encode array elements or prove a nonzero divisor")?;
                state.fresh_counter += 1;
                let id = format!("$array.{}", state.fresh_counter);
                state.current_vars.insert(id.clone(), value);
                state.var_types.insert(id.clone(), ty);
                *expr = Expr::Ident(id);
            }
            Expr::Index { .. } => {
                let (name, indices) = expr.map_path().ok_or("Expected map indices")?;
                let mut keys = Vec::new();
                for index in indices {
                    let mut key = index.clone();
                    self.lower(ctx, solver, &mut key, state)?;
                    keys.push(
                        expr_to_z3(ctx, &key, &state.current_vars, &state.signed_vars)
                            .ok_or("Cannot encode map key")?,
                    );
                }
                let map = state
                    .maps
                    .get(name)
                    .ok_or_else(|| format!("Unknown map '{name}'"))?;
                let value = map
                    .read(&map.key(keys).ok_or("Invalid map key")?)
                    .ok_or("Invalid map value")?;
                let ty = map.ty.map_parts().1.clone();
                state.fresh_counter += 1;
                let id = format!("$map.read.{}", state.fresh_counter);
                state.current_vars.insert(id.clone(), value);
                if type_is_signed(&ty) {
                    state.signed_vars.insert(id.clone());
                }
                state.var_types.insert(id.clone(), ty);
                *expr = Expr::Ident(id);
            }
            Expr::UnaryOp { operand, .. } => self.lower(ctx, solver, operand, state)?,
            Expr::FieldAccess { object, .. } => self.lower(ctx, solver, object, state)?,
            Expr::Alloc { arena, value } => {
                self.lower(ctx, solver, arena, state)?;
                self.lower(ctx, solver, value, state)?;
            }
            Expr::FnCall { name, args } => {
                for arg in args.iter_mut() {
                    self.lower(ctx, solver, arg, state)?;
                }
                let Some(function) = self.env.functions.get(name) else {
                    return Ok(());
                };
                if self.stack.contains(name)
                    || self.stack.len() >= 32
                    || self.expanded.get() >= 1024
                {
                    return Err(format!(
                        "Recursive or excessively nested call to '{name}' cannot be verified"
                    ));
                }
                self.expanded.set(self.expanded.get() + 1);
                self.stack.push(name.clone());
                let result = self.apply(ctx, solver, function, args, state);
                self.stack.pop();
                *expr = Expr::Ident(result?);
            }
            _ => {}
        }
        Ok(())
    }

    fn apply<'ctx>(
        &mut self,
        ctx: &'ctx Context,
        solver: &Solver<'ctx>,
        function: &FnDef,
        args: &[Expr],
        caller: &mut BodyEncoding<'ctx>,
    ) -> Result<String, String> {
        let name = &function.name;
        let scalar = Type::is_map_atom;
        let ret = function
            .return_type
            .as_ref()
            .filter(|ty| scalar(ty))
            .ok_or_else(|| format!("Cannot model non-scalar return of '{name}'"))?;
        if args.len() != function.params.len()
            || function
                .params
                .iter()
                .any(|p| !scalar(&p.ty) && !matches!(p.ty, Type::Map(_, _)))
        {
            return Err(format!(
                "Cannot model arguments of '{name}' as scalar values"
            ));
        }
        let mut vars = HashMap::new();
        let mut types = HashMap::new();
        let mut inputs = Maps::new();
        let mut updates = Vec::new();
        for (arg, param) in args.iter().zip(&function.params) {
            if matches!(param.ty, Type::Map(_, _)) {
                let Expr::Ident(n) = arg else {
                    return Err("Expected map binding".into());
                };
                inputs.insert(
                    param.name.clone(),
                    caller.maps.get(n).ok_or("Unbound map")?.clone(),
                );
                if param.is_mut {
                    updates.push((n.clone(), param.name.clone()));
                }
                types.insert(param.name.clone(), param.ty.clone());
                continue;
            }
            let value = expr_to_z3(ctx, arg, &caller.current_vars, &caller.signed_vars)
                .ok_or_else(|| format!("Cannot model argument '{}' of '{name}'", param.name))?;
            vars.insert(param.name.clone(), value);
            types.insert(param.name.clone(), param.ty.clone());
        }
        bind_constants(ctx, self.env, &mut vars, &mut types)?;
        let signed: HashSet<_> = types
            .iter()
            .filter(|(_, ty)| type_is_signed(ty.map_parts().1))
            .map(|(n, _)| n.clone())
            .collect();
        // Preconditions are obligations of the caller. Assuming them here would
        // discard precisely the inputs on which the callee cannot be trusted.
        for inv in function.assumes.iter().chain(
            function
                .invariants
                .iter()
                .filter(|inv| !invariant_uses_post(&inv.expr)),
        ) {
            let condition = invariant_to_z3(
                ctx,
                arrays::Bindings::new(solver, &types, self).guarded(&caller.path),
                &inv.expr,
                &vars,
                &HashMap::new(),
                &signed,
                (&inputs, &inputs),
            )
            .ok_or_else(|| format!("Cannot encode precondition of '{name}'"))?;
            solver.push();
            solver.assert(&caller.path);
            solver.assert(&condition.not());
            let verdict = solver.check();
            solver.pop(1);
            if verdict != SatResult::Unsat {
                return Err(format!("Cannot prove precondition of call to '{name}'"));
            }
        }
        let result = caller.fresh_bv(ctx, "$call");
        let key = format!("$call.{}", caller.fresh_counter);
        let outputs = HashMap::from([("result".into(), result.clone())]);
        let mut frame =
            BodyEncoding::new(ctx, true, vars, types, signed, caller.struct_sizes.clone());
        frame.wide_return = *ret == Type::U256;
        frame.maps = inputs;
        frame.outputs = maps::initial(ctx, &frame.var_types)?;
        frame.path = caller.path.clone();
        frame.fresh_counter = caller.fresh_counter;
        encode_block(ctx, solver, &function.body, &mut frame, &outputs, self);
        caller.fresh_counter = frame.fresh_counter;
        if !frame.failures.is_empty() {
            return Err(format!("Call to '{name}': {}", frame.failures.join(", ")));
        }
        if !frame.terminated {
            return Err(format!("Missing return in call to '{name}'"));
        }
        for (n, param) in updates {
            let m = caller.maps.get_mut(&n).unwrap();
            m.data = caller.path.ite(&frame.outputs[&param].data, &m.data);
        }
        caller.current_vars.insert(key.clone(), result);
        caller.var_types.insert(key.clone(), ret.clone());
        if type_is_signed(ret) {
            caller.signed_vars.insert(key.clone());
        }
        Ok(key)
    }
}

pub(super) fn bind_constants<'ctx>(
    ctx: &'ctx Context,
    env: &TypeEnv,
    vars: &mut HashMap<String, BV<'ctx>>,
    types: &mut HashMap<String, Type>,
) -> Result<(), String> {
    for (name, id) in &env.sequence_ids {
        vars.insert(name.clone(), BV::from_u64(ctx, *id, SOLVER_BV_WIDTH));
    }
    for (name, constant) in &env.constants {
        if vars.contains_key(name) {
            continue;
        }
        let value = expr_to_z3(ctx, &constant.value, vars, &HashSet::new())
            .ok_or_else(|| format!("Cannot model constant '{name}'"))?;
        vars.insert(name.clone(), value);
        types.insert(name.clone(), constant.ty.clone());
    }
    Ok(())
}
