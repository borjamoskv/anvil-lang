// ============================================================
// ANVIL VERIFIER — Z3 SMT Solver Integration
// "Where trust doesn't compile."
//
// Hoare Logic Verification:
// 1. Assert PRECONDITIONS (inputs are valid)
// 2. Assert BODY EFFECTS (assignments transform pre → post)
// 3. Apply FRAME RULE (unmodified vars: post == pre)
// 4. Check POSTCONDITIONS (try to find counterexample)
//    SAT → REJECTED (counterexample shown)
//    UNSAT → PROVEN
// ============================================================

use crate::core::ast::*;
use crate::core::typechecker::{ConstraintKind, TypeConstraint, TypeEnv};
use colored::Colorize;
use sha3::{Digest, Sha3_256};
use std::collections::{HashMap, HashSet};
use std::convert::TryInto;
use std::time::Instant;
use tracing::{info, info_span, warn};
use z3::ast::{Array, Ast, BV, Bool};
use z3::{Config, Context, FuncDecl, SatResult, Solver, Sort, Tactic};

mod arrays;
mod calls;
mod maps;
use calls::Calls;
use maps::{MapValue, Maps};

const SOLVER_BV_WIDTH: u32 = 256;
pub const DEFAULT_SOLVER_TIMEOUT_MS: u64 = 5000;

#[derive(Clone, Copy, Debug)]
pub struct VerifyOptions {
    pub timeout_ms: u64,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_SOLVER_TIMEOUT_MS,
        }
    }
}

#[derive(Debug)]
pub struct VerifyResult {
    pub fn_name: String,
    pub invariants_checked: usize,
    pub preconditions_count: usize,
    pub postconditions_count: usize,
    pub verified: bool,
    pub counterexample: Option<String>,
    pub duration_ms: f64,
    /// SHA3-256 of the solver assertion set — cryptographic anchor for CORTEX provenance.
    pub proof_hash: String,
    /// Non-fatal warnings (e.g., approximated invariants, uninterpreted functions)
    pub warnings: Vec<String>,
}

struct BodyEncoding<'ctx> {
    path: Bool<'ctx>,
    terminated: bool,
    wide_return: bool,
    expects_result: bool,
    hidden: HashMap<String, BV<'ctx>>,
    modified: HashSet<String>,
    current_vars: HashMap<String, BV<'ctx>>,
    maps: Maps<'ctx>,
    outputs: Maps<'ctx>,
    var_types: HashMap<String, Type>,
    signed_vars: HashSet<String>,
    failures: Vec<String>,
    fresh_counter: usize,
    struct_sizes: HashMap<String, usize>,
}

impl<'ctx> BodyEncoding<'ctx> {
    fn new(
        ctx: &'ctx Context,
        expects_result: bool,
        current_vars: HashMap<String, BV<'ctx>>,
        var_types: HashMap<String, Type>,
        signed_vars: HashSet<String>,
        struct_sizes: HashMap<String, usize>,
    ) -> Self {
        Self {
            path: Bool::from_bool(ctx, true),
            expects_result,
            terminated: false,
            wide_return: false,
            hidden: HashMap::new(),
            modified: HashSet::new(),
            current_vars,
            maps: HashMap::new(),
            outputs: HashMap::new(),
            var_types,
            signed_vars,
            failures: Vec::new(),
            fresh_counter: 0,
            struct_sizes,
        }
    }

    fn fresh_bv(&mut self, ctx: &'ctx Context, prefix: &str) -> BV<'ctx> {
        self.fresh_counter += 1;
        // Independent specification calls have distinct frames, even if
        // their local counters and names coincide with those of the body.
        BV::fresh_const(ctx, prefix, SOLVER_BV_WIDTH)
    }

    fn branch_from(&self, current_vars: HashMap<String, BV<'ctx>>) -> Self {
        Self {
            path: self.path.clone(),
            expects_result: self.expects_result,
            terminated: false,
            hidden: self.hidden.clone(),
            modified: HashSet::new(),
            current_vars,
            wide_return: self.wide_return,
            maps: self.maps.clone(),
            outputs: self.outputs.clone(),
            var_types: self.var_types.clone(),
            signed_vars: self.signed_vars.clone(),
            failures: Vec::new(),
            fresh_counter: self.fresh_counter,
            struct_sizes: self.struct_sizes.clone(),
        }
    }

    fn bind_local(&mut self, name: &str, value: BV<'ctx>) {
        if let Some(outer) = self.current_vars.insert(name.to_string(), value) {
            self.hidden.entry(name.to_string()).or_insert(outer);
        }
    }

    // Only the active path constrains its outputs. A returned path never participates
    // in the merge of the states that can reach the next statement.
    fn finish(
        &mut self,
        solver: &Solver<'ctx>,
        post: &HashMap<String, BV<'ctx>>,
        result: Option<BV<'ctx>>,
    ) {
        for (name, output) in &self.outputs {
            solver.assert(&self.path.implies(&output.data._eq(&self.maps[name].data)));
        }
        let mut names: Vec<_> = post.keys().collect();
        names.sort();
        for name in names {
            let value = if name == "result" && self.expects_result {
                result.as_ref()
            } else {
                self.hidden
                    .get(name)
                    .or_else(|| self.current_vars.get(name))
            };
            if let Some(value) = value {
                solver.assert(&self.path.implies(&post[name]._eq(value)));
            } else {
                self.failures.push(format!("Missing value for '{name}' on a function exit. A non-unit function must return a value on every path"));
            }
        }
        self.terminated = true;
    }
}

pub fn verify_program(program: &Program, type_env: &TypeEnv) -> Vec<VerifyResult> {
    verify_program_with_options(program, type_env, VerifyOptions::default())
}

pub fn verify_program_with_options(
    program: &Program,
    type_env: &TypeEnv,
    options: VerifyOptions,
) -> Vec<VerifyResult> {
    let struct_sizes = calculate_struct_sizes(program);
    let mut results = Vec::new();
    let no_contract_invs: Vec<Invariant> = Vec::new();
    for item in &program.items {
        match item {
            Item::Function(f) if !f.invariants.is_empty() => {
                results.push(verify_function(
                    f,
                    type_env,
                    &[],
                    &no_contract_invs,
                    options,
                    &struct_sizes,
                ));
            }
            Item::Contract(c) => {
                for f in c
                    .functions
                    .iter()
                    .filter(|f| !f.invariants.is_empty() || !c.invariants.is_empty())
                {
                    let mut result = verify_function(
                        f,
                        type_env,
                        &c.state_vars,
                        &c.invariants,
                        options,
                        &struct_sizes,
                    );
                    result.fn_name = format!("{}::{}", c.name, f.name);
                    results.push(result);
                }
            }
            _ => {}
        }
    }
    results
}

fn verify_function(
    func: &FnDef,
    type_env: &TypeEnv,
    state_vars: &[StateVar],
    contract_invariants: &[Invariant],
    options: VerifyOptions,
    struct_sizes: &HashMap<String, usize>,
) -> VerifyResult {
    let _span = info_span!("verify_function", fn_name = %func.name).entered();
    let start = Instant::now();

    // Extract raw preconditions first to find known constants
    let preconditions_raw: Vec<&Invariant> = func
        .invariants
        .iter()
        .filter(|inv| !invariant_uses_post(&inv.expr))
        .collect();
    let constants = collect_known_constants(&preconditions_raw);

    // Simplify the function AST
    let mut simplified_func = func.clone();
    simplified_func.invariants = simplified_func
        .invariants
        .into_iter()
        .map(|inv| Invariant {
            expr: simplify_invariant_expr(&inv.expr, &constants),
            span: inv.span,
        })
        .collect();
    simplified_func.assumes = simplified_func
        .assumes
        .into_iter()
        .map(|inv| Invariant {
            expr: simplify_invariant_expr(&inv.expr, &constants),
            span: inv.span,
        })
        .collect();
    // An entry constraint does not describe a mutable binding at a later return.
    // Keep references in the body so SSA can resolve the current value and sign.
    simplified_func.body = simplify_block(&simplified_func.body, &HashMap::new());

    // Simplify contract invariants
    let simplified_contract_invariants: Vec<Invariant> = contract_invariants
        .iter()
        .map(|inv| Invariant {
            expr: simplify_invariant_expr(&inv.expr, &constants),
            span: inv.span.clone(),
        })
        .collect();

    // Shadow func and contract_invariants so the rest of the function operates on the simplified AST
    let func = &simplified_func;
    let contract_invariants = &simplified_contract_invariants;

    let mut cfg = Config::new();
    cfg.set_timeout_msec(options.timeout_ms);
    let ctx = Context::new(&cfg);

    // Singularity [1/4]: Tensor-SMT Bypass Hook
    let _ = crate::singularity::TensorSMTEngine::default().guide_smt_search("verify_function_ctx");

    // Eliminate SSA equalities before solving wide bit-vector formulas.
    let tactic = Tactic::new(&ctx, "simplify")
        .and_then(&Tactic::new(&ctx, "solve-eqs"))
        .and_then(&Tactic::new(&ctx, "smt"));
    let solver = tactic.solver();

    // Singularity [4/4]: Inyectar topología de Mempool en la verificación matemática
    crate::singularity::MempoolAwareZ3::inject_mempool_topology(&solver, &ctx);

    // Create pre/post Z3 variables for all params
    let mut pre_vars: HashMap<String, BV> = HashMap::new();
    let mut post_vars: HashMap<String, BV> = HashMap::new();
    let mut param_types: HashMap<String, Type> = HashMap::new();

    for param in &func.params {
        if matches!(&param.ty, Type::Map(_, _)) {
            param_types.insert(param.name.clone(), param.ty.clone());
            continue;
        }
        let pre = BV::new_const(&ctx, param.name.as_str(), SOLVER_BV_WIDTH);
        let post = BV::new_const(
            &ctx,
            format!("{}_post", param.name).as_str(),
            SOLVER_BV_WIDTH,
        );
        pre_vars.insert(param.name.clone(), pre);
        post_vars.insert(param.name.clone(), post);
        param_types.insert(param.name.clone(), param.ty.clone());

        if let Type::Arena(_) = &param.ty {
            let offset_name = format!("{}_offset", param.name);
            let offset_pre = BV::from_i64(&ctx, 0, SOLVER_BV_WIDTH);
            pre_vars.insert(offset_name.clone(), offset_pre);
            param_types.insert(offset_name, Type::U64);
        }
    }

    // Populate state variables
    for var in state_vars {
        if matches!(&var.ty, Type::Map(_, _)) {
            param_types.insert(var.name.clone(), var.ty.clone());
            continue;
        }
        let pre = BV::new_const(&ctx, var.name.as_str(), SOLVER_BV_WIDTH);
        let post = BV::new_const(&ctx, format!("{}_post", var.name).as_str(), SOLVER_BV_WIDTH);
        pre_vars.insert(var.name.clone(), pre);
        post_vars.insert(var.name.clone(), post);
        param_types.insert(var.name.clone(), var.ty.clone());

        if let Type::Arena(_) = &var.ty {
            let offset_name = format!("{}_offset", var.name);
            let offset_pre = BV::from_i64(&ctx, 0, SOLVER_BV_WIDTH);
            pre_vars.insert(offset_name.clone(), offset_pre);
            param_types.insert(offset_name, Type::U64);
        }
    }

    if let Err(reason) = calls::bind_constants(&ctx, type_env, &mut pre_vars, &mut param_types) {
        return unverified_result(func, 0, 0, start, &reason);
    }

    // Register function return value in post_vars if it returns a non-unit type
    if let Some(ref ret_ty) = func.return_type {
        if *ret_ty != Type::Unit {
            let post = BV::new_const(&ctx, "result_post", SOLVER_BV_WIDTH);
            post_vars.insert("result".to_string(), post);
            param_types.insert("result".to_string(), ret_ty.clone());
        }
    }

    // Inject type constraints from the type checker
    // This bridges the gap between mathematical BV and silicon-bounded integers
    let mut local_constraints = type_constraints_for_function(func);
    for var in state_vars {
        local_constraints.extend(type_constraints_for_binding(&var.name, &var.ty));
    }
    if let Some(ref ret_ty) = func.return_type {
        if *ret_ty != Type::Unit {
            local_constraints.extend(type_constraints_for_binding("result", ret_ty));
        }
    }
    inject_type_constraints(&ctx, &solver, &pre_vars, &post_vars, &local_constraints);
    let mut signed_vars = signed_vars_from_constraints(&local_constraints);
    signed_vars.extend(
        param_types
            .iter()
            .filter(|(_, ty)| type_is_signed(ty))
            .map(|(name, _)| name.clone()),
    );

    let pre_maps = match maps::initial(&ctx, &param_types) {
        Ok(maps) => maps,
        Err(reason) => return unverified_result(func, 0, 0, start, &reason),
    };
    let post_maps = maps::initial(&ctx, &param_types).expect("same map types as pre-state");
    for (name, m) in &pre_maps {
        if type_is_signed(m.ty.map_parts().1) {
            signed_vars.insert(name.clone());
        }
    }
    let expanded = std::cell::Cell::new(0);
    let mut calls = Calls::new(type_env, struct_sizes, &expanded);
    // Classify invariants: preconditions vs postconditions
    let mut preconditions = Vec::new();
    let mut postconditions = Vec::new();

    for inv in &func.invariants {
        if invariant_uses_post(&inv.expr) {
            postconditions.push(inv);
        } else {
            preconditions.push(inv);
        }
    }

    // Contract-level invariants are assumed in pre-state and verified in post-state
    // They represent global truths that MUST survive every function execution
    let contract_pre_invs: Vec<&Invariant> = contract_invariants.iter().collect();

    // Step 0: Assert assumes (environment axioms — trusted, not proven)
    // These are the Frontera Determinista: facts about the external environment
    // that the verifier accepts without proof (e.g., chain state, oracle prices)
    for assumption in &func.assumes {
        match invariant_to_z3(
            &ctx,
            arrays::Bindings::new(&solver, &param_types, &calls),
            &assumption.expr,
            &pre_vars,
            &post_vars,
            &signed_vars,
            (&pre_maps, &post_maps),
        ) {
            Some(z3_assume) => solver.assert(&z3_assume),
            None => {
                return unverified_result(
                    func,
                    preconditions.len(),
                    postconditions.len() + contract_invariants.len(),
                    start,
                    "Assumption could not be encoded safely",
                );
            }
        }
    }

    // Step 1: Assert preconditions (function-level)
    for pre in &preconditions {
        match invariant_to_z3(
            &ctx,
            arrays::Bindings::new(&solver, &param_types, &calls),
            &pre.expr,
            &pre_vars,
            &post_vars,
            &signed_vars,
            (&pre_maps, &post_maps),
        ) {
            Some(z3_pre) => solver.assert(&z3_pre),
            None => {
                return unverified_result(
                    func,
                    preconditions.len(),
                    postconditions.len() + contract_invariants.len(),
                    start,
                    "Precondition could not be encoded safely",
                );
            }
        }
    }

    // Step 1b: Assert contract invariants hold in pre-state
    // (we assume the contract was in a valid state before this call)
    for inv in &contract_pre_invs {
        match invariant_to_z3(
            &ctx,
            arrays::Bindings::new(&solver, &param_types, &calls),
            &inv.expr,
            &pre_vars,
            &pre_vars,
            &signed_vars,
            (&pre_maps, &pre_maps),
        ) {
            Some(z3_inv) => solver.assert(&z3_inv),
            None => {
                return unverified_result(
                    func,
                    preconditions.len(),
                    postconditions.len() + contract_invariants.len(),
                    start,
                    "Contract pre-invariant could not be encoded safely",
                );
            }
        }
    }

    let entry_model = match solver.check() {
        SatResult::Sat => solver.get_model(),
        SatResult::Unsat => {
            return unverified_result(
                func,
                preconditions.len(),
                postconditions.len() + contract_invariants.len(),
                start,
                "Pre-state constraints are inconsistent; vacuous proof rejected",
            );
        }
        SatResult::Unknown => {
            return unverified_result(
                func,
                preconditions.len(),
                postconditions.len() + contract_invariants.len(),
                start,
                "Pre-state constraints are undecidable",
            );
        }
    };

    // Step 2: Encode body effects
    let body_encoding = encode_body_effects(
        &ctx,
        &solver,
        func,
        &pre_vars,
        &post_vars,
        &param_types,
        &signed_vars,
        &mut calls,
        &pre_maps,
        &post_maps,
    );

    // Each exit has already bound the result and the frame of unchanged variables.
    // Define verification state
    let mut all_verified = true;
    let mut counterexample = None;
    let mut global_invariants_checked = 0;
    let mut proof_obligations = Vec::new();

    // Do not report a postcondition counterexample built from unconstrained
    // outputs when the body itself (including a call obligation) could not be encoded.
    if !body_encoding.failures.is_empty() {
        return unverified_result(
            func,
            preconditions.len(),
            postconditions.len() + contract_invariants.len(),
            start,
            &format!(
                "Body encoding failed:\n{}",
                body_encoding.failures.join("\n")
            ),
        );
    }

    // Consistency is existential. Try the already established entry model
    // before repeating a symbolic search through the body's arithmetic.
    // These equalities must never constrain any proof obligation.
    let consistent = entry_model.is_some_and(|model| {
        solver.push();
        let mut names: Vec<_> = pre_vars.keys().collect();
        names.sort();
        for name in names {
            let var = &pre_vars[name];
            if let Some(value) = model.eval(var, true) {
                solver.assert(&var._eq(&value));
            }
        }
        let witnessed = solver.check() == SatResult::Sat;
        solver.pop(1);
        witnessed
    });
    let body_status = if consistent {
        SatResult::Sat
    } else {
        solver.check()
    };
    match body_status {
        SatResult::Sat => {}
        SatResult::Unsat => {
            all_verified = false;
            counterexample = Some(
                "Body/type constraints are inconsistent for a satisfiable pre-state".to_string(),
            );
        }
        SatResult::Unknown => {
            all_verified = false;
            counterexample = Some("Body/type constraint consistency is undecidable".to_string());
        }
    }

    // Step 3.5: Global Conservation & Inflation Defense
    if let (Some(pre_assets), Some(pre_supply), Some(post_assets), Some(post_supply)) = (
        pre_vars.get("total_assets"),
        pre_vars.get("total_supply"),
        post_vars.get("total_assets"),
        post_vars.get("total_supply"),
    ) {
        global_invariants_checked += 2;
        proof_obligations.push(
            "global:share_inflation_defense:assets_decreased_implies_supply_decreased".to_string(),
        );
        proof_obligations
            .push("global:conservation_ratio:pre_solvent_implies_post_solvent".to_string());

        // 1. Share Inflation Defense: if assets decreased, supply MUST have decreased
        solver.push();
        let assets_decreased = post_assets.bvult(pre_assets);
        let supply_decreased = post_supply.bvult(pre_supply);
        let inflation_defense = assets_decreased.implies(&supply_decreased);
        solver.assert(&inflation_defense.not());

        match solver.check() {
            SatResult::Sat => {
                all_verified = false;
                let mut ce = String::from(
                    "GLOBAL INVARIANT VIOLATED: Share Inflation detected! (Assets decreased but Supply did not)\n",
                );
                let model = solver
                    .get_model()
                    .expect("Z3 solver check returned Sat; model must be available");
                append_model_values(&mut ce, &model, &pre_vars, "");
                append_model_values(&mut ce, &model, &post_vars, "'");
                if counterexample.is_none() {
                    counterexample = Some(ce);
                }
            }
            SatResult::Unsat => {}
            SatResult::Unknown => {
                all_verified = false;
                if counterexample.is_none() {
                    counterexample = Some(
                        "Global invariant Share Inflation Defense: Z3 undecidable".to_string(),
                    );
                }
            }
        }
        solver.pop(1);

        // 2. Conservation Ratio: pre_solvent => post_solvent
        solver.push();
        let pre_solvent = pre_assets.bvuge(pre_supply);
        let post_solvent = post_assets.bvuge(post_supply);
        let conservation = pre_solvent.implies(&post_solvent);
        solver.assert(&conservation.not());

        match solver.check() {
            SatResult::Sat => {
                all_verified = false;
                let mut ce = String::from(
                    "GLOBAL INVARIANT VIOLATED: Conservation ratio compromised! (Protocol became undercollateralized)\n",
                );
                let model = solver
                    .get_model()
                    .expect("Z3 solver check returned Sat; model must be available");
                append_model_values(&mut ce, &model, &pre_vars, "");
                append_model_values(&mut ce, &model, &post_vars, "'");
                if counterexample.is_none() {
                    counterexample = Some(ce);
                }
            }
            SatResult::Unsat => {}
            SatResult::Unknown => {
                all_verified = false;
                if counterexample.is_none() {
                    counterexample =
                        Some("Global invariant Conservation Ratio: Z3 undecidable".to_string());
                }
            }
        }
        solver.pop(1);
    }

    // Step 3.6: Global Flashloan Atomicity Guard (Structural Defense)
    // If a transaction involves flashloan_debt, it MUST be fully repaid (0) at post-state.
    if let (Some(_pre_debt), Some(post_debt)) = (
        pre_vars.get("flashloan_debt"),
        post_vars.get("flashloan_debt"),
    ) {
        global_invariants_checked += 1;
        proof_obligations
            .push("global:flashloan_atomicity:debt_must_be_zero_at_post_state".to_string());

        solver.push();
        let zero = BV::from_i64(&ctx, 0, SOLVER_BV_WIDTH);
        let debt_is_zero = post_debt._eq(&zero);
        solver.assert(&debt_is_zero.not());

        match solver.check() {
            SatResult::Sat => {
                all_verified = false;
                let mut ce = String::from(
                    "GLOBAL INVARIANT VIOLATED: Flashloan Atomicity broken! (Debt remains unpaid)\n",
                );
                let model = solver
                    .get_model()
                    .expect("Z3 solver check returned Sat; model must be available");
                append_model_values(&mut ce, &model, &pre_vars, "");
                append_model_values(&mut ce, &model, &post_vars, "'");
                if counterexample.is_none() {
                    counterexample = Some(ce);
                }
            }
            SatResult::Unsat => {}
            SatResult::Unknown => {
                all_verified = false;
                if counterexample.is_none() {
                    counterexample =
                        Some("Global invariant Flashloan Atomicity: Z3 undecidable".to_string());
                }
            }
        }
        solver.pop(1);
    }

    let total_postconditions =
        postconditions.len() + contract_invariants.len() + global_invariants_checked;

    // Step 4: Verify function postconditions

    for (i, post_inv) in postconditions.iter().enumerate() {
        solver.push();
        match invariant_to_z3(
            &ctx,
            arrays::Bindings::new(&solver, &param_types, &calls),
            &post_inv.expr,
            &pre_vars,
            &post_vars,
            &signed_vars,
            (&pre_maps, &post_maps),
        ) {
            Some(z3_post) => {
                proof_obligations.push(format!("postcondition:{}:{:?}", i + 1, post_inv.expr));
                solver.assert(&z3_post.not());
                match solver.check() {
                    SatResult::Sat => {
                        all_verified = false;
                        let model = solver
                            .get_model()
                            .expect("Z3 solver check returned Sat; model must be available");
                        let mut ce = format!("Postcondition #{} violated:\n", i + 1);
                        append_model_values(&mut ce, &model, &pre_vars, "");
                        append_model_values(&mut ce, &model, &post_vars, "'");
                        counterexample = Some(ce);
                    }
                    SatResult::Unsat => { /* PROVEN */ }
                    SatResult::Unknown => {
                        all_verified = false;
                        counterexample = Some(format!("Postcondition #{}: Z3 undecidable", i + 1));
                    }
                }
            }
            None => {
                all_verified = false;
                counterexample = Some(format!(
                    "Postcondition #{} could not be encoded safely",
                    i + 1
                ));
            }
        }
        solver.pop(1);
    }

    // Step 5: Verify contract-level invariants hold in post-state
    for (i, contract_inv) in contract_invariants.iter().enumerate() {
        solver.push();
        // Contract invariants use post-state variables for both sides
        // because we're checking the state AFTER the function executes
        match invariant_to_z3(
            &ctx,
            arrays::Bindings::new(&solver, &param_types, &calls),
            &contract_inv.expr,
            &post_vars,
            &post_vars,
            &signed_vars,
            (&post_maps, &post_maps),
        ) {
            Some(z3_inv) => {
                proof_obligations.push(format!(
                    "contract_invariant:{}:{:?}",
                    i + 1,
                    contract_inv.expr
                ));
                solver.assert(&z3_inv.not());
                match solver.check() {
                    SatResult::Sat => {
                        all_verified = false;
                        let model = solver
                            .get_model()
                            .expect("Z3 solver check returned Sat; model must be available");
                        let mut ce = format!("Contract invariant #{} violated:\n", i + 1);
                        append_model_values(&mut ce, &model, &pre_vars, "");
                        append_model_values(&mut ce, &model, &post_vars, "'");
                        if counterexample.is_none() {
                            counterexample = Some(ce);
                        }
                    }
                    SatResult::Unsat => { /* PROVEN — contract invariant preserved */ }
                    SatResult::Unknown => {
                        all_verified = false;
                        if counterexample.is_none() {
                            counterexample =
                                Some(format!("Contract invariant #{}: Z3 undecidable", i + 1));
                        }
                    }
                }
            }
            None => {
                all_verified = false;
                if counterexample.is_none() {
                    counterexample = Some(format!(
                        "Contract invariant #{} could not be encoded safely",
                        i + 1
                    ));
                }
            }
        }
        solver.pop(1);
    }

    // Compute proof hash: SHA3-256 over the solver's assertion set.
    // This is the cryptographic anchor that CORTEX-Persist uses to link
    // a persisted fact back to the Z3 proof that justified it.
    let proof_hash = {
        let mut assertions: Vec<String> = solver
            .get_assertions()
            .iter()
            .map(|assertion| format!("{}", assertion))
            .collect();
        assertions.sort();
        proof_obligations.sort();

        let mut hasher = Sha3_256::new();
        for assertion in assertions {
            hasher.update(b"assertion:");
            hasher.update(assertion.as_bytes());
            hasher.update([0]);
        }
        for obligation in proof_obligations {
            hasher.update(b"obligation:");
            hasher.update(obligation.as_bytes());
            hasher.update([0]);
        }
        hex::encode(hasher.finalize())
    };

    let result = VerifyResult {
        fn_name: func.name.clone(),
        invariants_checked: func.invariants.len() + contract_invariants.len(),
        preconditions_count: preconditions.len(),
        postconditions_count: total_postconditions,
        verified: all_verified,
        counterexample,
        duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        proof_hash,
        warnings: Vec::new(),
    };

    if result.verified {
        info!(
            fn_name = %result.fn_name,
            duration_ms = result.duration_ms,
            proof_hash = %&result.proof_hash[..16],
            "Function verified"
        );
    } else {
        warn!(
            fn_name = %result.fn_name,
            duration_ms = result.duration_ms,
            "Function verification FAILED"
        );
    }

    result
}

fn unverified_result(
    func: &FnDef,
    preconditions_count: usize,
    postconditions_count: usize,
    start: Instant,
    reason: &str,
) -> VerifyResult {
    let mut hasher = Sha3_256::new();
    hasher.update(func.name.as_bytes());
    hasher.update([0]);
    hasher.update(reason.as_bytes());

    VerifyResult {
        fn_name: func.name.clone(),
        invariants_checked: func.invariants.len(),
        preconditions_count,
        postconditions_count,
        verified: false,
        counterexample: Some(reason.to_string()),
        duration_ms: start.elapsed().as_secs_f64() * 1000.0,
        proof_hash: hex::encode(hasher.finalize()),
        warnings: Vec::new(),
    }
}

fn append_model_values<'ctx>(
    output: &mut String,
    model: &z3::Model<'ctx>,
    vars: &HashMap<String, BV<'ctx>>,
    suffix: &str,
) {
    let mut names: Vec<&String> = vars.keys().collect();
    names.sort();
    for name in names {
        if let Some(var) = vars.get(name) {
            if let Some(val) = model.eval(var, true) {
                output.push_str(&format!("  {}{} = {}\n", name, suffix, val));
            }
        }
    }
}

// --- Invariant classification ---

fn invariant_uses_post(inv: &InvariantExpr) -> bool {
    match inv {
        InvariantExpr::Comparison { left, right, .. } => {
            inv_term_uses_post(left) || inv_term_uses_post(right)
        }
        InvariantExpr::And(a, b) | InvariantExpr::Or(a, b) => {
            invariant_uses_post(a) || invariant_uses_post(b)
        }
        InvariantExpr::Not(a) => invariant_uses_post(a),
        InvariantExpr::Forall { domain, body, .. } | InvariantExpr::Exists { domain, body, .. } => {
            inv_term_uses_post(domain) || invariant_uses_post(body)
        }
        InvariantExpr::True => false,
    }
}

fn inv_term_uses_post(term: &InvTerm) -> bool {
    match term {
        InvTerm::Var { is_post, .. } | InvTerm::FieldAccess { is_post, .. } => *is_post,
        InvTerm::BinOp { left, right, .. } => inv_term_uses_post(left) || inv_term_uses_post(right),
        InvTerm::Index {
            is_post, indices, ..
        } => *is_post || indices.iter().any(inv_term_uses_post),
        InvTerm::FnCall { args, .. } => args.iter().any(inv_term_uses_post),
        InvTerm::Sequence(e) => arrays::uses_post(e),
        InvTerm::Literal(_) | InvTerm::BigLiteral(_) => false,
    }
}

fn signed_vars_from_constraints(constraints: &[TypeConstraint]) -> HashSet<String> {
    constraints
        .iter()
        .filter_map(|constraint| match constraint.kind {
            ConstraintKind::SignedBound { .. } => Some(constraint.var_name.clone()),
            _ => None,
        })
        .collect()
}

fn type_constraints_for_function(func: &FnDef) -> Vec<TypeConstraint> {
    func.params
        .iter()
        .flat_map(|param| type_constraints_for_binding(&param.name, &param.ty))
        .collect()
}

fn type_constraints_for_binding(name: &str, ty: &Type) -> Vec<TypeConstraint> {
    let mut constraints = Vec::new();
    match ty {
        Type::U8 => {
            push_nonnegative_constraint(&mut constraints, name);
            push_upper_constraint(&mut constraints, name, 8);
        }
        Type::U16 => {
            push_nonnegative_constraint(&mut constraints, name);
            push_upper_constraint(&mut constraints, name, 16);
        }
        Type::U32 => {
            push_nonnegative_constraint(&mut constraints, name);
            push_upper_constraint(&mut constraints, name, 32);
        }
        Type::U64 | Type::Gas => {
            push_nonnegative_constraint(&mut constraints, name);
            push_upper_constraint(&mut constraints, name, 64);
        }
        Type::U128 => {
            push_nonnegative_constraint(&mut constraints, name);
            push_upper_constraint(&mut constraints, name, 128);
        }
        Type::Address | Type::Bool => {
            push_upper_constraint(&mut constraints, name, ty.word_bits().unwrap())
        }
        Type::U256 | Type::Wallet | Type::TxHash => {
            push_nonnegative_constraint(&mut constraints, name);
            push_upper_constraint(&mut constraints, name, 256);
        }
        Type::I8 => push_signed_constraint(&mut constraints, name, 8),
        Type::I16 => push_signed_constraint(&mut constraints, name, 16),
        Type::I32 => push_signed_constraint(&mut constraints, name, 32),
        Type::I64 => push_signed_constraint(&mut constraints, name, 64),
        Type::I128 => push_signed_constraint(&mut constraints, name, 128),
        _ => {}
    }

    constraints
}

fn push_nonnegative_constraint(constraints: &mut Vec<TypeConstraint>, name: &str) {
    constraints.push(TypeConstraint {
        var_name: name.to_string(),
        kind: ConstraintKind::NonNegative,
    });
}

fn push_upper_constraint(constraints: &mut Vec<TypeConstraint>, name: &str, bits: u32) {
    constraints.push(TypeConstraint {
        var_name: name.to_string(),
        kind: ConstraintKind::UpperBound { bits },
    });
}

fn push_signed_constraint(constraints: &mut Vec<TypeConstraint>, name: &str, bits: u32) {
    constraints.push(TypeConstraint {
        var_name: name.to_string(),
        kind: ConstraintKind::SignedBound { bits },
    });
}

fn type_is_signed(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128
    )
}

fn type_rank_for_verifier(ty: &Type) -> u32 {
    match ty {
        Type::U8 | Type::I8 => 1,
        Type::U16 | Type::I16 => 2,
        Type::U32 | Type::I32 => 3,
        Type::U64 | Type::I64 => 4,
        Type::U128 | Type::I128 => 5,
        Type::U256 => 6,
        _ => 0,
    }
}

fn promote_types_for_verifier(a: &Type, b: &Type) -> Type {
    if type_rank_for_verifier(a) >= type_rank_for_verifier(b) {
        a.clone()
    } else {
        b.clone()
    }
}

fn infer_negated_expr_type_for_verifier(
    expr: &Expr,
    var_types: &HashMap<String, Type>,
) -> Option<Type> {
    match expr {
        Expr::IntLit(n) if *n >= 0 && *n <= 128 => Some(Type::I8),
        Expr::IntLit(n) if *n >= 0 && *n <= 32768 => Some(Type::I16),
        Expr::IntLit(n) if *n >= 0 && *n <= 2147483648 => Some(Type::I32),
        Expr::IntLit(n) if *n >= 0 && *n <= 9223372036854775808_i128 => Some(Type::I64),
        Expr::IntLit(_) => Some(Type::I128),
        Expr::BigIntLit(n) if decimal_lte(n, I128_MIN_ABS_DEC) => Some(Type::I128),
        Expr::BigIntLit(_) => None,
        _ => infer_expr_type_for_verifier(expr, var_types).filter(type_is_signed),
    }
}

fn infer_expr_type_for_verifier(expr: &Expr, var_types: &HashMap<String, Type>) -> Option<Type> {
    match expr {
        Expr::IntLit(n) => {
            if *n >= 0 && *n <= 255 {
                Some(Type::U8)
            } else if *n >= 0 && *n <= 65535 {
                Some(Type::U16)
            } else if *n >= 0 && *n <= 4294967295 {
                Some(Type::U32)
            } else if *n >= 0 && *n <= u64::MAX as i128 {
                Some(Type::U64)
            } else if *n >= 0 {
                Some(Type::U128)
            } else if *n >= i64::MIN as i128 {
                Some(Type::I64)
            } else {
                Some(Type::I128)
            }
        }
        Expr::BigIntLit(_) | Expr::HexLit(_) => Some(Type::U256),
        Expr::BoolLit(_) => Some(Type::Bool),
        Expr::ArrayLit(xs) => crate::core::typechecker::array_type(xs, &|e| {
            infer_expr_type_for_verifier(e, var_types)
        }),
        Expr::StringLit(_) => Some(Type::String),
        Expr::AddressLit(_) => Some(Type::Address),
        Expr::Ident(name) => var_types.get(name).cloned(),
        Expr::BinOp { left, op, right } => match op {
            BinOp::Eq
            | BinOp::Neq
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::Lte
            | BinOp::Gte
            | BinOp::And
            | BinOp::Or => Some(Type::Bool),
            _ => match (
                infer_expr_type_for_verifier(left, var_types),
                infer_expr_type_for_verifier(right, var_types),
            ) {
                (Some(left), Some(right)) => Some(promote_types_for_verifier(&left, &right)),
                (Some(ty), None) | (None, Some(ty)) => Some(ty),
                _ => None,
            },
        },
        Expr::UnaryOp { op, operand } => match op {
            UnaryOp::Not => Some(Type::Bool),
            UnaryOp::Neg => infer_negated_expr_type_for_verifier(operand, var_types),
        },
        Expr::Alloc { arena, value } => {
            let arena_ty = infer_expr_type_for_verifier(arena, var_types);
            match arena_ty {
                Some(Type::Arena(_)) => {
                    let val_ty = infer_expr_type_for_verifier(value, var_types)?;
                    Some(Type::Named(format!(
                        "*{}",
                        format_type_for_verifier(&val_ty)
                    )))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

// --- Body encoding (SSA transformation) ---
// Sequential assignments to the same variable are encoded as
// intermediate Z3 vars: a += x; a += y → a_1 = a + x; a_post = a_1 + y
// This eliminates the unsoundness of overwriting Z3 assertions.

fn encode_body_effects<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    func: &FnDef,
    pre_vars: &HashMap<String, BV<'ctx>>,
    post_vars: &HashMap<String, BV<'ctx>>,
    param_types: &HashMap<String, Type>,
    signed_vars: &HashSet<String>,
    calls: &mut Calls<'_>,
    pre_maps: &Maps<'ctx>,
    post_maps: &Maps<'ctx>,
) -> BodyEncoding<'ctx> {
    let mut encoding = BodyEncoding::new(
        ctx,
        !matches!(func.return_type, None | Some(Type::Unit)),
        pre_vars.clone(),
        param_types.clone(),
        signed_vars.clone(),
        calls.struct_sizes.clone(),
    );
    encoding.wide_return = func.return_type == Some(Type::U256);
    encoding.maps = pre_maps.clone();
    encoding.outputs = post_maps.clone();
    encode_block(ctx, solver, &func.body, &mut encoding, post_vars, calls);
    if !encoding.terminated && encoding.failures.is_empty() {
        encoding.finish(solver, post_vars, None);
    }
    encoding
}

fn encode_block<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    body: &Block,
    encoding: &mut BodyEncoding<'ctx>,
    post_vars: &HashMap<String, BV<'ctx>>,
    calls: &mut Calls<'_>,
) {
    for stmt in &body.stmts {
        if let Stmt::Let {
            name,
            ty: Some(ty @ Type::Map(_, _)),
            value,
            ..
        } = stmt
        {
            if !value.empty_map() {
                encoding.failures.push("Expected Map()".into());
                return;
            }
            match MapValue::new(ctx, ty, true) {
                Ok(map) => {
                    encoding.maps.insert(name.clone(), map);
                    encoding.var_types.insert(name.clone(), ty.clone());
                }
                Err(e) => {
                    encoding.failures.push(e);
                    return;
                }
            }
            continue;
        }
        let mut lowered;
        let stmt = match stmt {
            Stmt::Return(Some(e))
            | Stmt::Expr(e)
            | Stmt::Let { value: e, .. }
            | Stmt::Ghost { value: e, .. }
            | Stmt::Assign { value: e, .. }
            | Stmt::If { condition: e, .. }
            | Stmt::Assert { condition: e, .. }
                if needs_lowering(e) =>
            {
                lowered = stmt.clone();
                let expr = match &mut lowered {
                    Stmt::Return(Some(e))
                    | Stmt::Expr(e)
                    | Stmt::Let { value: e, .. }
                    | Stmt::Ghost { value: e, .. }
                    | Stmt::Assign { value: e, .. }
                    | Stmt::If { condition: e, .. }
                    | Stmt::Assert { condition: e, .. } => e,
                    _ => unreachable!(),
                };
                if let Err(reason) = calls.lower(ctx, solver, expr, encoding) {
                    encoding.failures.push(reason);
                    return;
                }
                &lowered
            }
            _ => stmt,
        };
        match stmt {
            Stmt::Assign {
                target: LValue::Index { object, indices },
                op,
                value,
            } => {
                if let Err(e) =
                    maps::write(ctx, solver, encoding, calls, object, indices, op, value)
                {
                    encoding.failures.push(e);
                    return;
                }
            }
            Stmt::Assign { target, op, value } => {
                if let LValue::Ident(name) = target {
                    if let Some(current) = encoding.current_vars.get(name).cloned() {
                        if matches!(op, AssignOp::DivAssign | AssignOp::ModAssign)
                            && encoding.var_types.get(name) == Some(&Type::U256)
                        {
                            if let Some(v) = expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            ) {
                                if let Err(e) = maps::nonzero(ctx, solver, &encoding.path, &v) {
                                    encoding.failures.push(e);
                                    return;
                                }
                            }
                        }
                        let target_is_signed = encoding.signed_vars.contains(name);
                        // Evaluate the RHS using current variable values (not pre!)
                        let encoded = match op {
                            AssignOp::Assign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            ),
                            AssignOp::AddAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvadd(&v)),
                            AssignOp::SubAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvsub(&v)),
                            AssignOp::MulAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvmul(&v)),
                            AssignOp::DivAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| {
                                if target_is_signed
                                    || expr_uses_signed_var(value, &encoding.signed_vars)
                                {
                                    current.bvsdiv(&v)
                                } else {
                                    current.bvudiv(&v)
                                }
                            }),
                            AssignOp::ModAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| {
                                if target_is_signed {
                                    current.bvsrem(&v)
                                } else {
                                    current.bvurem(&v)
                                }
                            }),
                            AssignOp::BitAndAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvand(&v)),
                            AssignOp::BitOrAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvor(&v)),
                            AssignOp::BitXorAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvxor(&v)),
                            AssignOp::ShlAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| current.bvshl(&v)),
                            AssignOp::ShrAssign => expr_to_z3(
                                ctx,
                                value,
                                &encoding.current_vars,
                                &encoding.signed_vars,
                            )
                            .map(|v| {
                                if target_is_signed {
                                    current.bvashr(&v)
                                } else {
                                    current.bvlshr(&v)
                                }
                            }),
                        };

                        if let Some(result) = encoded {
                            process_alloc_side_effects(value, ctx, solver, encoding);

                            let ssa_var = encoding.fresh_bv(ctx, &format!("{}_ssa", name));

                            // Assert: ssa_var == computed_result
                            solver.assert(&ssa_var._eq(&result));

                            // Update current value to the new SSA variable
                            encoding.current_vars.insert(name.clone(), ssa_var);
                            encoding.modified.insert(name.clone());
                        } else {
                            encoding.failures.push(format!(
                                "Assignment to '{}' could not be encoded safely",
                                name
                            ));
                        }
                    } else {
                        encoding.failures.push(format!(
                            "Assignment to unknown variable '{}' could not be encoded",
                            name
                        ));
                    }
                } else {
                    encoding.failures.push(format!(
                        "Assignment target {:?} is not supported by the verifier",
                        target
                    ));
                }
            }
            Stmt::Let {
                name, ty, value, ..
            } => {
                if encoding.maps.contains_key(name) {
                    encoding
                        .failures
                        .push(format!("Cannot shadow map '{name}'"));
                    return;
                }
                if let Some(Type::Arena(capacity)) = ty {
                    let offset_name = format!("{}_offset", name);
                    let offset_val = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH);
                    encoding.current_vars.insert(offset_name, offset_val);
                    encoding
                        .var_types
                        .insert(name.clone(), Type::Arena(*capacity));

                    let local_var = encoding.fresh_bv(ctx, &format!("local_{}", name));
                    solver.assert(&local_var._eq(&BV::from_i64(ctx, 0, SOLVER_BV_WIDTH)));
                    encoding.bind_local(name, local_var);
                } else if let Some(z3_val) =
                    expr_to_z3(ctx, value, &encoding.current_vars, &encoding.signed_vars)
                {
                    process_alloc_side_effects(value, ctx, solver, encoding);

                    let local_var = encoding.fresh_bv(ctx, &format!("local_{}", name));
                    solver.assert(&encoding.path.implies(&local_var._eq(&z3_val)));
                    if let Some(binding_ty) = ty
                        .clone()
                        .or_else(|| infer_expr_type_for_verifier(value, &encoding.var_types))
                    {
                        if type_is_signed(&binding_ty) {
                            encoding.signed_vars.insert(name.clone());
                        }
                        inject_constraints_for_var(
                            ctx,
                            solver,
                            &local_var,
                            &type_constraints_for_binding(name, &binding_ty),
                        );
                        encoding.var_types.insert(name.clone(), binding_ty);
                    }

                    encoding.bind_local(name, local_var);
                } else {
                    encoding
                        .failures
                        .push(format!("let '{}' could not be encoded safely", name));
                }
            }
            Stmt::While {
                condition,
                invariants,
                body,
            } => {
                process_alloc_side_effects(condition, ctx, solver, encoding);
                // Prove loop invariants are true before entering the loop.
                for (i, inv) in invariants.iter().enumerate() {
                    match invariant_to_z3_with_current(
                        ctx,
                        arrays::Bindings::new(solver, &encoding.var_types, calls)
                            .guarded(&encoding.path),
                        &inv.expr,
                        &encoding.current_vars,
                        &encoding.signed_vars,
                        &encoding.maps,
                    ) {
                        Some(z3_inv) => {
                            solver.push();
                            solver.assert(&encoding.path);
                            solver.assert(&z3_inv.not());
                            match solver.check() {
                                SatResult::Unsat => {}
                                SatResult::Sat => encoding.failures.push(format!(
                                    "Loop invariant #{} is not established before the loop",
                                    i + 1
                                )),
                                SatResult::Unknown => encoding.failures.push(format!(
                                    "Loop invariant #{} establishment is undecidable",
                                    i + 1
                                )),
                            }
                            solver.pop(1);
                        }
                        None => encoding.failures.push(format!(
                            "Loop invariant #{} could not be encoded safely",
                            i + 1
                        )),
                    }
                }

                // The loop may have run any number of times before this head.
                let mut writes = collect_modified_vars(body);
                maps::collect_call_writes(body, calls, &mut writes);
                for name in writes {
                    if let Some(map) = encoding.maps.get_mut(&name) {
                        *map = MapValue::new(ctx, &map.ty, false).expect("validated map type");
                    }
                }
                // Pick an arbitrary loop head, including the zero-iteration case.
                // A head can lead to normal exit, a function return or a back edge.
                let mut modified: Vec<_> = collect_modified_vars(body)
                    .into_iter()
                    .filter(|name| encoding.current_vars.contains_key(name))
                    .collect();
                modified.sort();
                for name in modified {
                    let head = encoding.fresh_bv(ctx, &format!("{}_loop_head", name));
                    if let Some(ty) = encoding.var_types.get(&name) {
                        inject_constraints_for_var(
                            ctx,
                            solver,
                            &head,
                            &type_constraints_for_binding(&name, ty),
                        );
                    }
                    encoding.current_vars.insert(name.clone(), head);
                    encoding.modified.insert(name);
                }
                for inv in invariants {
                    if let Some(cond) = invariant_to_z3_with_current(
                        ctx,
                        arrays::Bindings::new(solver, &encoding.var_types, calls)
                            .guarded(&encoding.path),
                        &inv.expr,
                        &encoding.current_vars,
                        &encoding.signed_vars,
                        &encoding.maps,
                    ) {
                        solver.assert(&encoding.path.implies(&cond));
                    }
                }
                let mut head_condition = condition.clone();
                if let Err(reason) = calls.lower(ctx, solver, &mut head_condition, encoding) {
                    encoding.failures.push(reason);
                    return;
                }
                let Some(guard) = condition_to_z3(
                    ctx,
                    &head_condition,
                    &encoding.current_vars,
                    &encoding.signed_vars,
                ) else {
                    encoding
                        .failures
                        .push("Loop condition could not be encoded safely".into());
                    return;
                };
                let mut iteration = encoding.branch_from(encoding.current_vars.clone());
                iteration.path = Bool::and(ctx, &[&encoding.path, &guard]);
                encode_block(ctx, solver, body, &mut iteration, post_vars, calls);
                encoding.fresh_counter = iteration.fresh_counter;
                encoding.failures.append(&mut iteration.failures);

                if !iteration.terminated {
                    // Only continuing paths have to re-establish the invariant.
                    // Returns already constrain the function outputs under their guard.
                    for (i, inv) in invariants.iter().enumerate() {
                        match invariant_to_z3_with_current(
                            ctx,
                            arrays::Bindings::new(solver, &iteration.var_types, calls)
                                .guarded(&iteration.path),
                            &inv.expr,
                            &iteration.current_vars,
                            &encoding.signed_vars,
                            &iteration.maps,
                        ) {
                            Some(cond) => {
                                solver.push();
                                solver.assert(&iteration.path);
                                solver.assert(&cond.not());
                                match solver.check() {
                                    SatResult::Unsat => {}
                                    SatResult::Sat => encoding.failures.push(format!(
                                        "Loop invariant #{} is not preserved by the loop body",
                                        i + 1
                                    )),
                                    SatResult::Unknown => encoding.failures.push(format!(
                                        "Loop invariant #{} preservation is undecidable",
                                        i + 1
                                    )),
                                }
                                solver.pop(1);
                            }
                            None => encoding.failures.push(format!(
                                "Loop invariant #{} could not be encoded after the loop body",
                                i + 1
                            )),
                        }
                    }
                    // A back edge is not a function exit. The arbitrary head above
                    // already covers the next iteration, so exclude it from the exits.
                    solver.assert(&iteration.path.not());
                }
                encoding.path = Bool::and(ctx, &[&encoding.path, &guard.not()]);
            }
            Stmt::If {
                condition,
                then_block,
                else_block,
            } => {
                let Some(cond) = condition_to_z3(
                    ctx,
                    condition,
                    &encoding.current_vars,
                    &encoding.signed_vars,
                ) else {
                    encoding
                        .failures
                        .push("If condition could not be encoded safely".into());
                    return;
                };
                process_alloc_side_effects(condition, ctx, solver, encoding);
                let mut yes = encoding.branch_from(encoding.current_vars.clone());
                let mut no = encoding.branch_from(encoding.current_vars.clone());
                yes.path = Bool::and(ctx, &[&encoding.path, &cond]);
                no.path = Bool::and(ctx, &[&encoding.path, &cond.not()]);
                if matches!(condition, Expr::BoolLit(false)) {
                    yes.terminated = true;
                } else {
                    encode_block(ctx, solver, then_block, &mut yes, post_vars, calls);
                }
                no.fresh_counter = yes.fresh_counter;
                if matches!(condition, Expr::BoolLit(true)) {
                    no.terminated = true;
                } else if let Some(block) = else_block {
                    encode_block(ctx, solver, block, &mut no, post_vars, calls);
                }
                encoding.fresh_counter = no.fresh_counter;
                encoding.failures.append(&mut yes.failures);
                encoding.failures.append(&mut no.failures);
                if yes.terminated && no.terminated {
                    encoding.terminated = true;
                    return;
                }

                for (name, map) in &mut encoding.maps {
                    map.data = if yes.terminated {
                        no.maps[name].data.clone()
                    } else if no.terminated {
                        yes.maps[name].data.clone()
                    } else {
                        cond.ite(&yes.maps[name].data, &no.maps[name].data)
                    };
                }
                // A name declared only in a child block is out of scope at the join.
                let mut names: Vec<_> = yes
                    .modified
                    .union(&no.modified)
                    .filter(|name| encoding.current_vars.contains_key(*name))
                    .collect();
                names.sort();
                for name in names {
                    let at_join = |arm: &BodyEncoding<'ctx>| {
                        if !encoding.hidden.contains_key(name) {
                            if let Some(outer) = arm.hidden.get(name) {
                                return outer.clone();
                            }
                        }
                        arm.current_vars[name].clone()
                    };
                    let value = if yes.terminated {
                        at_join(&no)
                    } else if no.terminated {
                        at_join(&yes)
                    } else {
                        cond.ite(&at_join(&yes), &at_join(&no))
                    };
                    encoding.current_vars.insert(name.clone(), value);
                    encoding.modified.insert(name.clone());
                }
                encoding.path = if yes.terminated {
                    no.path
                } else if no.terminated {
                    yes.path
                } else {
                    Bool::or(ctx, &[&yes.path, &no.path])
                };
            }
            Stmt::Ghost {
                name, ty, value, ..
            } => {
                // Ghost variables exist only in the proof domain.
                // Create a Z3 variable and bind it to the expression value.
                // These are NOT compiled to silicon — they exist for Z3 reasoning only.
                if let Some(z3_val) =
                    expr_to_z3(ctx, value, &encoding.current_vars, &encoding.signed_vars)
                {
                    let ghost_var = encoding.fresh_bv(ctx, &format!("ghost_{}", name));
                    solver.assert(&encoding.path.implies(&ghost_var._eq(&z3_val)));
                    if type_is_signed(ty) {
                        encoding.signed_vars.insert(name.clone());
                    }
                    inject_constraints_for_var(
                        ctx,
                        solver,
                        &ghost_var,
                        &type_constraints_for_binding(name, ty),
                    );
                    encoding.var_types.insert(name.clone(), ty.clone());
                    encoding.bind_local(name, ghost_var);
                } else {
                    encoding
                        .failures
                        .push(format!("ghost '{}' could not be encoded safely", name));
                }
            }
            Stmt::Assert { condition, message } => {
                let cond_opt = condition_to_z3(
                    ctx,
                    condition,
                    &encoding.current_vars,
                    &encoding.signed_vars,
                );
                process_alloc_side_effects(condition, ctx, solver, encoding);
                match cond_opt {
                    Some(cond) => {
                        solver.push();
                        solver.assert(&encoding.path);
                        solver.assert(&cond.not());
                        match solver.check() {
                            SatResult::Unsat => {
                                solver.pop(1);
                                solver.assert(&encoding.path.implies(&cond));
                            }
                            SatResult::Sat => {
                                solver.pop(1);
                                let label = message
                                    .as_deref()
                                    .map(|m| format!(": {}", m))
                                    .unwrap_or_default();
                                encoding
                                    .failures
                                    .push(format!("assertion can fail{}", label));
                            }
                            SatResult::Unknown => {
                                solver.pop(1);
                                encoding
                                    .failures
                                    .push("assertion is undecidable".to_string());
                            }
                        }
                    }
                    None => encoding
                        .failures
                        .push("assertion could not be encoded safely".to_string()),
                }
            }
            Stmt::Emit { args, .. } => {
                for arg in args {
                    process_alloc_side_effects(arg, ctx, solver, encoding);
                }
            }
            Stmt::Expr(expr) => {
                process_alloc_side_effects(expr, ctx, solver, encoding);
                if needs_lowering(expr) {
                    encoding.failures.push(
                        "Function-call expression statements are not modeled by the verifier"
                            .to_string(),
                    );
                }
            }
            Stmt::Return(expr) => {
                let result = if let Some(expr) = expr {
                    let value =
                        expr_to_z3(ctx, expr, &encoding.current_vars, &encoding.signed_vars);
                    process_alloc_side_effects(expr, ctx, solver, encoding);
                    if value.is_none() {
                        encoding
                            .failures
                            .push("return expression could not be encoded safely".into());
                    }
                    value
                } else {
                    None
                };
                encoding.finish(solver, post_vars, result);
                return;
            }
        }
    }
}

// Collect all variable names that are assigned in a block
fn collect_modified_vars(block: &Block) -> HashSet<String> {
    let mut modified = HashSet::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Assign {
                target: LValue::Ident(name) | LValue::Index { object: name, .. },
                ..
            } => {
                modified.insert(name.clone());
            }
            Stmt::While { body, .. } => {
                modified.extend(collect_modified_vars(body));
            }
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                modified.extend(collect_modified_vars(then_block));
                if let Some(eb) = else_block {
                    modified.extend(collect_modified_vars(eb));
                }
            }
            _ => {}
        }
    }
    modified
}

// Evaluate invariant expression using a single set of "current" variables
// Used for loop invariants where we don't have a pre/post split
fn invariant_to_z3_with_current<'ctx>(
    ctx: &'ctx Context,
    arrays: arrays::Bindings<'_, 'ctx>,
    inv: &InvariantExpr,
    vars: &HashMap<String, BV<'ctx>>,
    signed_vars: &HashSet<String>,
    maps: &Maps<'ctx>,
) -> Option<Bool<'ctx>> {
    // Reuse the standard invariant_to_z3 by passing current vars as both pre and post
    invariant_to_z3(ctx, arrays, inv, vars, vars, signed_vars, (maps, maps))
}

// Convert an Anvil Expr (used as a condition) to a Z3 Bool
// Handles comparisons like `counter > 0`, `i <= n`, and identifier-based conditions
fn condition_to_z3<'ctx>(
    ctx: &'ctx Context,
    expr: &Expr,
    vars: &HashMap<String, BV<'ctx>>,
    signed_vars: &HashSet<String>,
) -> Option<Bool<'ctx>> {
    match expr {
        Expr::BinOp { left, op, right } => match op {
            BinOp::Gt | BinOp::Lt | BinOp::Gte | BinOp::Lte | BinOp::Eq | BinOp::Neq => {
                let signed = expr_comparison_is_signed(left, right, signed_vars);
                if signed && (!signed_expr_literals_safe(left) || !signed_expr_literals_safe(right))
                {
                    return None;
                }
                let l = expr_to_z3(ctx, left, vars, signed_vars)?;
                let r = expr_to_z3(ctx, right, vars, signed_vars)?;
                Some(compare_expr_bv(&l, op, &r, signed))
            }
            BinOp::And => {
                let l = condition_to_z3(ctx, left, vars, signed_vars)?;
                let r = condition_to_z3(ctx, right, vars, signed_vars)?;
                Some(Bool::and(ctx, &[&l, &r]))
            }
            BinOp::Or => {
                let l = condition_to_z3(ctx, left, vars, signed_vars)?;
                let r = condition_to_z3(ctx, right, vars, signed_vars)?;
                Some(Bool::or(ctx, &[&l, &r]))
            }
            _ => None,
        },
        Expr::BoolLit(b) => Some(Bool::from_bool(ctx, *b)),
        Expr::Ident(name) => {
            // Boolean identifier: treat as `name != 0`
            if let Some(var) = vars.get(name.as_str()) {
                let zero = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH);
                Some(var._eq(&zero).not())
            } else {
                None
            }
        }
        Expr::UnaryOp {
            op: UnaryOp::Not,
            operand,
        } => {
            let inner = condition_to_z3(ctx, operand, vars, signed_vars)?;
            Some(inner.not())
        }
        _ => None,
    }
}

// --- Type constraint injection ---
// Bridges the thermodynamic gap: Z3 Int is unbounded, but silicon is not.
// u64 has exactly 2^64 states. Every bit beyond that is a lie.

fn decimal_pow2(exp: u32) -> String {
    let mut digits = vec![1u8];
    for _ in 0..exp {
        let mut carry = 0u8;
        for digit in &mut digits {
            let doubled = *digit * 2 + carry;
            *digit = doubled % 10;
            carry = doubled / 10;
        }
        if carry > 0 {
            digits.push(carry);
        }
    }
    digits.iter().rev().map(|d| char::from(b'0' + *d)).collect()
}

const I128_MIN_ABS_DEC: &str = "170141183460469231731687303715884105728";

fn canonical_decimal(s: &str) -> String {
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn decimal_lte(a: &str, b: &str) -> bool {
    let a = canonical_decimal(a);
    let b = canonical_decimal(b);
    a.len() < b.len() || (a.len() == b.len() && a <= b)
}

fn bv_from_i128<'ctx>(ctx: &'ctx Context, value: i128) -> Option<BV<'ctx>> {
    if value >= 0 {
        BV::from_str(ctx, SOLVER_BV_WIDTH, &value.to_string())
    } else {
        let magnitude = BV::from_str(ctx, SOLVER_BV_WIDTH, &value.unsigned_abs().to_string())?;
        Some(BV::from_i64(ctx, 0, SOLVER_BV_WIDTH).bvsub(&magnitude))
    }
}

fn bv_from_decimal<'ctx>(ctx: &'ctx Context, value: &str) -> Option<BV<'ctx>> {
    let trimmed = value.trim();
    let magnitude = trimmed.strip_prefix('-').unwrap_or(trimmed);
    let bv = BV::from_str(ctx, SOLVER_BV_WIDTH, magnitude)?;
    if trimmed.starts_with('-') {
        Some(BV::from_i64(ctx, 0, SOLVER_BV_WIDTH).bvsub(&bv))
    } else {
        Some(bv)
    }
}

fn bv_pow2<'ctx>(ctx: &'ctx Context, bits: u32) -> Option<BV<'ctx>> {
    BV::from_str(ctx, SOLVER_BV_WIDTH, &decimal_pow2(bits))
}

fn inject_type_constraints<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    pre_vars: &HashMap<String, BV<'ctx>>,
    post_vars: &HashMap<String, BV<'ctx>>,
    constraints: &[TypeConstraint],
) {
    let zero = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH);

    for constraint in constraints {
        // Apply to pre-state variable
        if let Some(pre_var) = pre_vars.get(&constraint.var_name) {
            inject_constraint_for_var(ctx, solver, pre_var, constraint, &zero);
        }

        // Apply to post-state variable (the result must also be in bounds)
        if let Some(post_var) = post_vars.get(&constraint.var_name) {
            inject_constraint_for_var(ctx, solver, post_var, constraint, &zero);
        }
    }
}

fn inject_constraints_for_var<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    var: &BV<'ctx>,
    constraints: &[TypeConstraint],
) {
    let zero = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH);
    for constraint in constraints {
        inject_constraint_for_var(ctx, solver, var, constraint, &zero);
    }
}

fn inject_constraint_for_var<'ctx>(
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    var: &BV<'ctx>,
    constraint: &TypeConstraint,
    zero: &BV<'ctx>,
) {
    match &constraint.kind {
        ConstraintKind::NonNegative => {
            solver.assert(&var.bvuge(zero));
        }
        ConstraintKind::UpperBound { bits } => {
            if *bits < SOLVER_BV_WIDTH {
                let upper = bv_pow2(ctx, *bits)
                    .expect("UpperBound: bitwidth must be valid bitvector exponent");
                solver.assert(&var.bvult(&upper));
            }
        }
        ConstraintKind::SignedBound { bits } => {
            if *bits < SOLVER_BV_WIDTH {
                let upper = bv_pow2(ctx, *bits - 1)
                    .expect("SignedBound: bitwidth must be valid bitvector exponent");
                let lower = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH).bvsub(&upper);
                solver.assert(&var.bvsge(&lower));
                solver.assert(&var.bvslt(&upper));
            }
        }
    }
}

// --- Z3 translation ---

fn expr_to_z3<'ctx>(
    ctx: &'ctx Context,
    expr: &Expr,
    vars: &HashMap<String, BV<'ctx>>,
    signed_vars: &HashSet<String>,
) -> Option<BV<'ctx>> {
    match expr {
        Expr::StringLit(_) => vars.get(&expr.sequence_key()).cloned(),
        Expr::IntLit(n) => bv_from_i128(ctx, *n),
        Expr::BigIntLit(n) => bv_from_decimal(ctx, n),
        Expr::AddressLit(a) => bv_from_decimal(ctx, &crate::core::parser::hex_to_decimal(a).ok()?),
        Expr::BoolLit(b) => {
            // Encode booleans as integers: true=1, false=0
            Some(BV::from_i64(ctx, if *b { 1 } else { 0 }, SOLVER_BV_WIDTH))
        }
        Expr::Ident(name) => vars.get(name.trim()).cloned(),
        Expr::BinOp { left, op, right } => {
            match op {
                // Arithmetic operations
                BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Mod
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr => {
                    let signed = expr_comparison_is_signed(left, right, signed_vars);
                    if signed
                        && (!signed_expr_literals_safe(left) || !signed_expr_literals_safe(right))
                    {
                        return None;
                    }
                    let l = expr_to_z3(ctx, left, vars, signed_vars)?;
                    let r = expr_to_z3(ctx, right, vars, signed_vars)?;
                    Some(match op {
                        BinOp::Add => l.bvadd(&r),
                        BinOp::Sub => l.bvsub(&r),
                        BinOp::Mul => l.bvmul(&r),
                        BinOp::Div if signed => l.bvsdiv(&r),
                        BinOp::Div => l.bvudiv(&r),
                        BinOp::Mod if signed => l.bvsrem(&r),
                        BinOp::Mod => l.bvurem(&r),
                        BinOp::BitAnd => l.bvand(&r),
                        BinOp::BitOr => l.bvor(&r),
                        BinOp::BitXor => l.bvxor(&r),
                        BinOp::Shl => l.bvshl(&r),
                        BinOp::Shr if signed => l.bvashr(&r),
                        BinOp::Shr => l.bvlshr(&r),
                        _ => unreachable!(),
                    })
                }
                // Comparison/logical operations → encode as 0/1 integer
                BinOp::Eq
                | BinOp::Neq
                | BinOp::Lt
                | BinOp::Gt
                | BinOp::Lte
                | BinOp::Gte
                | BinOp::And
                | BinOp::Or => {
                    // These produce boolean results; encode as if-then-else: cond ? 1 : 0
                    let one = BV::from_i64(ctx, 1, SOLVER_BV_WIDTH);
                    let z = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH);
                    match op {
                        BinOp::Eq
                        | BinOp::Neq
                        | BinOp::Lt
                        | BinOp::Gt
                        | BinOp::Lte
                        | BinOp::Gte => {
                            let signed = expr_comparison_is_signed(left, right, signed_vars);
                            if signed
                                && (!signed_expr_literals_safe(left)
                                    || !signed_expr_literals_safe(right))
                            {
                                return None;
                            }
                            let l = expr_to_z3(ctx, left, vars, signed_vars)?;
                            let r = expr_to_z3(ctx, right, vars, signed_vars)?;
                            let cond = compare_expr_bv(&l, op, &r, signed);
                            Some(cond.ite(&one, &z))
                        }
                        BinOp::And => {
                            let l = expr_to_z3(ctx, left, vars, signed_vars)?;
                            let r = expr_to_z3(ctx, right, vars, signed_vars)?;
                            let l_bool = l._eq(&z).not();
                            let r_bool = r._eq(&z).not();
                            let both = Bool::and(ctx, &[&l_bool, &r_bool]);
                            Some(both.ite(&one, &z))
                        }
                        BinOp::Or => {
                            let l = expr_to_z3(ctx, left, vars, signed_vars)?;
                            let r = expr_to_z3(ctx, right, vars, signed_vars)?;
                            let l_bool = l._eq(&z).not();
                            let r_bool = r._eq(&z).not();
                            let either = Bool::or(ctx, &[&l_bool, &r_bool]);
                            Some(either.ite(&one, &z))
                        }
                        _ => None,
                    }
                }
            }
        }
        Expr::UnaryOp { op, operand } => {
            let val = expr_to_z3(ctx, operand, vars, signed_vars)?;
            match op {
                UnaryOp::Neg => Some(BV::from_i64(ctx, 0, SOLVER_BV_WIDTH).bvsub(&val)),
                UnaryOp::Not => {
                    let z = BV::from_i64(ctx, 0, SOLVER_BV_WIDTH);
                    let one = BV::from_i64(ctx, 1, SOLVER_BV_WIDTH);
                    let is_zero = val._eq(&z);
                    Some(is_zero.ite(&one, &z))
                }
            }
        }
        Expr::FnCall { name, args } => {
            let z3_args: Option<Vec<BV<'ctx>>> = args
                .iter()
                .map(|arg| expr_to_z3(ctx, arg, vars, signed_vars))
                .collect();
            apply_uninterpreted_bv_fn(ctx, name, &z3_args?)
        }
        Expr::FieldAccess { object, field } => {
            // Field access: encode as {object}_{field} variable lookup
            let obj_name = match object.as_ref() {
                Expr::Ident(n) => n.clone(),
                _ => return None,
            };
            let composite = format!("{}_{}", obj_name, field);
            vars.get(&composite).cloned()
        }
        Expr::Alloc { arena, value: _ } => {
            let arena_name = match &**arena {
                Expr::Ident(n) => n.trim().to_string(),
                _ => return None,
            };
            let offset_var_name = format!("{}_offset", arena_name);
            vars.get(&offset_var_name).cloned()
        }
        _ => None,
    }
}

fn apply_uninterpreted_bv_fn<'ctx>(
    ctx: &'ctx Context,
    name: &str,
    args: &[BV<'ctx>],
) -> Option<BV<'ctx>> {
    let bv_sort = Sort::bitvector(ctx, SOLVER_BV_WIDTH);
    let domain_sorts: Vec<Sort<'ctx>> = (0..args.len())
        .map(|_| Sort::bitvector(ctx, SOLVER_BV_WIDTH))
        .collect();
    let domain_refs: Vec<&Sort<'ctx>> = domain_sorts.iter().collect();
    let decl = FuncDecl::new(
        ctx,
        format!("__fn_{}_arity_{}", sanitize_symbol(name), args.len()),
        &domain_refs,
        &bv_sort,
    );
    let arg_refs: Vec<&dyn Ast<'ctx>> = args.iter().map(|arg| arg as &dyn Ast<'ctx>).collect();
    decl.apply(&arg_refs).try_into().ok()
}

fn sanitize_symbol(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn signed_expr_literals_safe(expr: &Expr) -> bool {
    match expr {
        Expr::BigIntLit(n) => decimal_lte(n, I128_MIN_ABS_DEC),
        Expr::BinOp { left, right, .. } => {
            signed_expr_literals_safe(left) && signed_expr_literals_safe(right)
        }
        Expr::UnaryOp { operand, .. } => signed_expr_literals_safe(operand),
        Expr::FnCall { args, .. } => args.iter().all(signed_expr_literals_safe),
        Expr::MethodCall { object, args, .. } => {
            signed_expr_literals_safe(object) && args.iter().all(signed_expr_literals_safe)
        }
        Expr::FieldAccess { object, .. } => signed_expr_literals_safe(object),
        Expr::Index { object, index } => {
            signed_expr_literals_safe(object) && signed_expr_literals_safe(index)
        }
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            signed_expr_literals_safe(condition)
                && block_signed_literals_safe(then_block)
                && else_block.as_ref().is_none_or(block_signed_literals_safe)
        }
        Expr::Block(block) => block_signed_literals_safe(block),
        _ => true,
    }
}

fn block_signed_literals_safe(block: &Block) -> bool {
    block.stmts.iter().all(|stmt| match stmt {
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::Ghost { value, .. } => {
            signed_expr_literals_safe(value)
        }
        Stmt::Return(Some(expr))
        | Stmt::Assert {
            condition: expr, ..
        } => signed_expr_literals_safe(expr),
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => {
            signed_expr_literals_safe(condition)
                && block_signed_literals_safe(then_block)
                && else_block.as_ref().is_none_or(block_signed_literals_safe)
        }
        Stmt::While {
            condition, body, ..
        } => signed_expr_literals_safe(condition) && block_signed_literals_safe(body),
        Stmt::Emit { args, .. } => args.iter().all(signed_expr_literals_safe),
        Stmt::Expr(expr) => signed_expr_literals_safe(expr),
        _ => true,
    })
}

fn signed_inv_literals_safe(term: &InvTerm) -> bool {
    match term {
        InvTerm::BigLiteral(n) => decimal_lte(n, I128_MIN_ABS_DEC),
        InvTerm::BinOp { left, right, .. } => {
            signed_inv_literals_safe(left) && signed_inv_literals_safe(right)
        }
        InvTerm::FnCall { args, .. } => args.iter().all(signed_inv_literals_safe),
        _ => true,
    }
}

fn compare_expr_bv<'ctx>(
    left: &BV<'ctx>,
    op: &BinOp,
    right: &BV<'ctx>,
    signed: bool,
) -> Bool<'ctx> {
    match op {
        BinOp::Eq => left._eq(right),
        BinOp::Neq => left._eq(right).not(),
        BinOp::Lt if signed => left.bvslt(right),
        BinOp::Gt if signed => left.bvsgt(right),
        BinOp::Lte if signed => left.bvsle(right),
        BinOp::Gte if signed => left.bvsge(right),
        BinOp::Lt => left.bvult(right),
        BinOp::Gt => left.bvugt(right),
        BinOp::Lte => left.bvule(right),
        BinOp::Gte => left.bvuge(right),
        _ => unreachable!("non-comparison operator passed to compare_expr_bv"),
    }
}

fn compare_inv_bv<'ctx>(left: &BV<'ctx>, op: &CmpOp, right: &BV<'ctx>, signed: bool) -> Bool<'ctx> {
    match op {
        CmpOp::Eq => left._eq(right),
        CmpOp::Neq => left._eq(right).not(),
        CmpOp::Lt if signed => left.bvslt(right),
        CmpOp::Gt if signed => left.bvsgt(right),
        CmpOp::Lte if signed => left.bvsle(right),
        CmpOp::Gte if signed => left.bvsge(right),
        CmpOp::Lt => left.bvult(right),
        CmpOp::Gt => left.bvugt(right),
        CmpOp::Lte => left.bvule(right),
        CmpOp::Gte => left.bvuge(right),
    }
}

fn expr_comparison_is_signed(left: &Expr, right: &Expr, signed_vars: &HashSet<String>) -> bool {
    expr_uses_signed_var(left, signed_vars) || expr_uses_signed_var(right, signed_vars)
}

fn expr_uses_signed_var(expr: &Expr, signed_vars: &HashSet<String>) -> bool {
    match expr {
        Expr::Ident(name) => signed_vars.contains(name),
        Expr::IntLit(n) => *n < 0,
        Expr::UnaryOp {
            op: UnaryOp::Neg, ..
        } => true,
        Expr::BinOp { left, right, .. } => {
            expr_uses_signed_var(left, signed_vars) || expr_uses_signed_var(right, signed_vars)
        }
        Expr::UnaryOp { operand, .. } => expr_uses_signed_var(operand, signed_vars),
        Expr::FnCall { args, .. } => args
            .iter()
            .any(|arg| expr_uses_signed_var(arg, signed_vars)),
        Expr::MethodCall { object, args, .. } => {
            expr_uses_signed_var(object, signed_vars)
                || args
                    .iter()
                    .any(|arg| expr_uses_signed_var(arg, signed_vars))
        }
        Expr::FieldAccess { object, field } => {
            if let Expr::Ident(object_name) = object.as_ref() {
                signed_vars.contains(&format!("{}_{}", object_name, field))
            } else {
                expr_uses_signed_var(object, signed_vars)
            }
        }
        Expr::Index { object, index } => {
            expr_uses_signed_var(object, signed_vars) || expr_uses_signed_var(index, signed_vars)
        }
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_uses_signed_var(condition, signed_vars)
                || block_uses_signed_var(then_block, signed_vars)
                || else_block
                    .as_ref()
                    .is_some_and(|block| block_uses_signed_var(block, signed_vars))
        }
        Expr::Block(block) => block_uses_signed_var(block, signed_vars),
        _ => false,
    }
}

fn needs_lowering(expr: &Expr) -> bool {
    match expr {
        Expr::BinOp {
            op: BinOp::Div | BinOp::Mod,
            ..
        } => true,
        Expr::ArrayLit(_) | Expr::FnCall { .. } => true,
        Expr::BinOp { left, right, .. } => needs_lowering(left) || needs_lowering(right),
        Expr::UnaryOp { operand, .. } => needs_lowering(operand),
        Expr::MethodCall { object, args, .. } => {
            needs_lowering(object) || args.iter().any(needs_lowering)
        }
        Expr::FieldAccess { object, .. } => needs_lowering(object),
        Expr::Index { .. } => true,
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            needs_lowering(condition)
                || block_needs_lowering(then_block)
                || else_block.as_ref().is_some_and(block_needs_lowering)
        }
        Expr::Block(block) => block_needs_lowering(block),
        _ => false,
    }
}

fn block_needs_lowering(block: &Block) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::Ghost { value, .. } => {
            needs_lowering(value)
        }
        Stmt::Return(Some(expr))
        | Stmt::Assert {
            condition: expr, ..
        } => needs_lowering(expr),
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => {
            needs_lowering(condition)
                || block_needs_lowering(then_block)
                || else_block.as_ref().is_some_and(block_needs_lowering)
        }
        Stmt::While {
            condition, body, ..
        } => needs_lowering(condition) || block_needs_lowering(body),
        Stmt::Emit { args, .. } => args.iter().any(needs_lowering),
        Stmt::Expr(expr) => needs_lowering(expr),
        _ => false,
    })
}

fn block_uses_signed_var(block: &Block, signed_vars: &HashSet<String>) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::Ghost { value, .. } => {
            expr_uses_signed_var(value, signed_vars)
        }
        Stmt::Return(Some(expr))
        | Stmt::Assert {
            condition: expr, ..
        } => expr_uses_signed_var(expr, signed_vars),
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => {
            expr_uses_signed_var(condition, signed_vars)
                || block_uses_signed_var(then_block, signed_vars)
                || else_block
                    .as_ref()
                    .is_some_and(|block| block_uses_signed_var(block, signed_vars))
        }
        Stmt::While {
            condition, body, ..
        } => {
            expr_uses_signed_var(condition, signed_vars) || block_uses_signed_var(body, signed_vars)
        }
        Stmt::Emit { args, .. } => args
            .iter()
            .any(|arg| expr_uses_signed_var(arg, signed_vars)),
        _ => false,
    })
}

fn inv_comparison_is_signed(
    left: &InvTerm,
    right: &InvTerm,
    signed_vars: &HashSet<String>,
) -> bool {
    inv_term_uses_signed_var(left, signed_vars) || inv_term_uses_signed_var(right, signed_vars)
}

fn inv_term_uses_signed_var(term: &InvTerm, signed_vars: &HashSet<String>) -> bool {
    match term {
        InvTerm::Index { object, .. } => signed_vars.contains(object),
        InvTerm::Var { name, .. } => signed_vars.contains(name),
        InvTerm::FieldAccess { object, field, .. } => {
            signed_vars.contains(&format!("{}_{}", object, field))
        }
        InvTerm::BinOp { left, right, .. } => {
            inv_term_uses_signed_var(left, signed_vars)
                || inv_term_uses_signed_var(right, signed_vars)
        }
        InvTerm::FnCall { args, .. } => args
            .iter()
            .any(|arg| inv_term_uses_signed_var(arg, signed_vars)),
        InvTerm::Literal(n) => *n < 0,
        InvTerm::Sequence(_) | InvTerm::BigLiteral(_) => false,
    }
}

fn invariant_to_z3<'ctx>(
    ctx: &'ctx Context,
    arrays: arrays::Bindings<'_, 'ctx>,
    inv: &InvariantExpr,
    pre_vars: &HashMap<String, BV<'ctx>>,
    post_vars: &HashMap<String, BV<'ctx>>,
    signed_vars: &HashSet<String>,
    maps: (&Maps<'ctx>, &Maps<'ctx>),
) -> Option<Bool<'ctx>> {
    match inv {
        InvariantExpr::Comparison { left, op, right } => {
            let signed = inv_comparison_is_signed(left, right, signed_vars);
            if signed && (!signed_inv_literals_safe(left) || !signed_inv_literals_safe(right)) {
                return None;
            }
            let l = inv_term_to_z3(ctx, arrays, left, pre_vars, post_vars, signed_vars, maps)?;
            let r = inv_term_to_z3(ctx, arrays, right, pre_vars, post_vars, signed_vars, maps)?;
            Some(compare_inv_bv(&l, op, &r, signed))
        }
        InvariantExpr::And(a, b) | InvariantExpr::Or(a, b) => {
            let lhs = invariant_to_z3(ctx, arrays, a, pre_vars, post_vars, signed_vars, maps)?;
            let and = matches!(inv, InvariantExpr::And(..));
            let evaluate = if and { lhs.clone() } else { lhs.not() };
            let guard = match arrays.guard {
                Some(parent) => Bool::and(ctx, &[parent, &evaluate]),
                None => evaluate,
            };
            let rhs = invariant_to_z3(
                ctx,
                arrays.guarded(&guard),
                b,
                pre_vars,
                post_vars,
                signed_vars,
                maps,
            )?;
            Some(if and {
                Bool::and(ctx, &[&lhs, &rhs])
            } else {
                Bool::or(ctx, &[&lhs, &rhs])
            })
        }
        InvariantExpr::Not(a) => {
            Some(invariant_to_z3(ctx, arrays, a, pre_vars, post_vars, signed_vars, maps)?.not())
        }
        InvariantExpr::True => Some(Bool::from_bool(ctx, true)),
        InvariantExpr::Forall { var, domain, body }
        | InvariantExpr::Exists { var, domain, body } => {
            // Resolve the upper bound before introducing a fresh local binder.
            let upper =
                inv_term_to_z3(ctx, arrays, domain, pre_vars, post_vars, signed_vars, maps)?;
            let bound = BV::fresh_const(ctx, "quantified", SOLVER_BV_WIDTH);
            let mut pre = pre_vars.clone();
            let mut post = post_vars.clone();
            let mut signed = signed_vars.clone();
            signed.remove(var);
            pre.insert(var.clone(), bound.clone());
            post.insert(var.clone(), bound.clone());
            let predicate = invariant_to_z3(ctx, arrays, body, &pre, &post, &signed, maps)?;
            let range = if inv_term_uses_signed_var(domain, signed_vars) {
                let positive = upper.bvsgt(&BV::from_u64(ctx, 0, SOLVER_BV_WIDTH));
                Bool::and(ctx, &[&positive, &bound.bvult(&upper)])
            } else {
                bound.bvult(&upper)
            };
            Some(if matches!(inv, InvariantExpr::Forall { .. }) {
                z3::ast::forall_const(ctx, &[&bound], &[], &range.implies(&predicate))
            } else {
                z3::ast::exists_const(ctx, &[&bound], &[], &Bool::and(ctx, &[&range, &predicate]))
            })
        }
    }
}

fn inv_term_to_z3<'ctx>(
    ctx: &'ctx Context,
    arrays: arrays::Bindings<'_, 'ctx>,
    term: &InvTerm,
    pre_vars: &HashMap<String, BV<'ctx>>,
    post_vars: &HashMap<String, BV<'ctx>>,
    signed_vars: &HashSet<String>,
    maps: (&Maps<'ctx>, &Maps<'ctx>),
) -> Option<BV<'ctx>> {
    match term {
        InvTerm::Index {
            object,
            indices,
            is_post,
        } => {
            let map = if *is_post {
                maps.1.get(object)?
            } else {
                maps.0.get(object)?
            };
            let values = indices
                .iter()
                .map(|idx| inv_term_to_z3(ctx, arrays, idx, pre_vars, post_vars, signed_vars, maps))
                .collect::<Option<Vec<_>>>()?;
            map.read(&map.key(values)?)
        }
        InvTerm::Sequence(e) => arrays::Values {
            ctx,
            bindings: arrays,
            pre: pre_vars,
            post: post_vars,
            signed: signed_vars,
            maps,
        }
        .encode(e, arrays.guard.unwrap_or(&Bool::from_bool(ctx, true))),
        InvTerm::Literal(n) => bv_from_i128(ctx, *n),
        InvTerm::BigLiteral(n) => bv_from_decimal(ctx, n),
        InvTerm::Var { name, is_post } => {
            if *is_post {
                post_vars.get(name).cloned()
            } else {
                pre_vars.get(name).cloned()
            }
        }
        InvTerm::BinOp { left, op, right } => {
            let signed = inv_comparison_is_signed(left, right, signed_vars);
            if signed && (!signed_inv_literals_safe(left) || !signed_inv_literals_safe(right)) {
                return None;
            }
            let l = inv_term_to_z3(ctx, arrays, left, pre_vars, post_vars, signed_vars, maps)?;
            let r = inv_term_to_z3(ctx, arrays, right, pre_vars, post_vars, signed_vars, maps)?;
            Some(match op {
                ArithOp::Add => l.bvadd(&r),
                ArithOp::Sub => l.bvsub(&r),
                ArithOp::Mul => l.bvmul(&r),
                ArithOp::Div if signed => l.bvsdiv(&r),
                ArithOp::Div => l.bvudiv(&r),
                ArithOp::Mod if signed => l.bvsrem(&r),
                ArithOp::Mod => l.bvurem(&r),
                ArithOp::BitAnd => l.bvand(&r),
                ArithOp::BitOr => l.bvor(&r),
                ArithOp::BitXor => l.bvxor(&r),
                ArithOp::Shl => l.bvshl(&r),
                ArithOp::Shr if signed => l.bvashr(&r),
                ArithOp::Shr => l.bvlshr(&r),
            })
        }
        InvTerm::FieldAccess {
            object,
            field,
            is_post,
        } => {
            let n = format!("{}_{}", object, field);
            if *is_post {
                post_vars.get(&n).cloned()
            } else {
                pre_vars.get(&n).cloned()
            }
        }
        InvTerm::FnCall { name, args } => {
            let z3_args: Option<Vec<BV<'ctx>>> = args
                .iter()
                .map(|arg| inv_term_to_z3(ctx, arrays, arg, pre_vars, post_vars, signed_vars, maps))
                .collect();
            apply_uninterpreted_bv_fn(ctx, name, &z3_args?)
        }
    }
}

// --- Pretty printing ---

pub fn print_results(results: &[VerifyResult]) {
    println!();
    println!(
        "{}",
        "╔══════════════════════════════════════════════════╗".bright_blue()
    );
    println!(
        "{}",
        "║         ANVIL VERIFICATION REPORT                ║".bright_blue()
    );
    println!(
        "{}",
        "╚══════════════════════════════════════════════════╝".bright_blue()
    );
    println!();

    let mut total = 0;
    let mut passed = 0;

    for r in results {
        total += r.postconditions_count;
        if r.verified {
            passed += r.postconditions_count;
            println!(
                "  {} {} — {} preconditions, {} postconditions verified ({} invariants) in {:.3}ms",
                "✓".bright_green().bold(),
                r.fn_name.bright_white().bold(),
                r.preconditions_count,
                r.postconditions_count,
                r.invariants_checked,
                r.duration_ms,
            );
            println!(
                "    🔐 proof: {}…{}",
                &r.proof_hash[..16],
                &r.proof_hash[r.proof_hash.len() - 8..],
            );
        } else {
            println!(
                "  {} {} — VERIFICATION FAILED",
                "✗".bright_red().bold(),
                r.fn_name.bright_white().bold(),
            );
            if let Some(ce) = &r.counterexample {
                for line in ce.lines() {
                    println!("    {}", line.bright_red());
                }
            }
        }
    }

    println!();
    if passed == total && total > 0 {
        println!(
            "  {} All {}/{} postconditions proven. Zero trust required.",
            "█".bright_green(),
            passed,
            total
        );
    } else if total == 0 {
        println!("  {} No postconditions to verify.", "█".bright_yellow());
    } else {
        println!(
            "  {} {}/{} postconditions proven. {} FAILED.",
            "█".bright_red(),
            passed,
            total,
            total - passed
        );
    }
    println!();
}

// ============================================================
// ALGEBRAIC SIMPLIFICATION & CONSTANT PROPAGATION ENGINE
// ============================================================

fn collect_known_constants(preconditions: &[&Invariant]) -> HashMap<String, i128> {
    let mut constants = HashMap::new();
    for pre in preconditions {
        if let InvariantExpr::Comparison {
            left,
            op: CmpOp::Eq,
            right,
        } = &pre.expr
        {
            match (left.as_ref(), right.as_ref()) {
                (
                    InvTerm::Var {
                        name,
                        is_post: false,
                    },
                    right_term,
                ) => {
                    if let Some(val) = get_literal_val(right_term) {
                        constants.insert(name.clone(), val);
                    }
                }
                (
                    left_term,
                    InvTerm::Var {
                        name,
                        is_post: false,
                    },
                ) => {
                    if let Some(val) = get_literal_val(left_term) {
                        constants.insert(name.clone(), val);
                    }
                }
                _ => {}
            }
        }
    }
    constants
}

fn get_literal_val(term: &InvTerm) -> Option<i128> {
    match term {
        InvTerm::Literal(val) => Some(*val),
        InvTerm::BigLiteral(s) => s.parse::<i128>().ok(),
        _ => None,
    }
}

fn get_expr_literal_val(expr: &Expr) -> Option<i128> {
    match expr {
        Expr::IntLit(val) => Some(*val),
        Expr::BigIntLit(s) => s.parse::<i128>().ok(),
        _ => None,
    }
}

fn simplify_inv_term(
    term: &InvTerm,
    constants: &HashMap<String, i128>,
    in_arith_op: bool,
) -> InvTerm {
    match term {
        InvTerm::Var { name, is_post } => {
            if !*is_post && in_arith_op {
                if let Some(&val) = constants.get(name) {
                    return InvTerm::Literal(val);
                }
            }
            term.clone()
        }
        InvTerm::BinOp { left, op, right } => {
            let left_sim = simplify_inv_term(left, constants, true);
            let right_sim = simplify_inv_term(right, constants, true);

            // Keep division until signedness is known. A shift rounds negative
            // quotients down, and cancelling factors can hide bit-vector overflow.
            // Leave overflow to the 256-bit solver instead of wrapping at i128.
            if let (Some(a), Some(b)) = (get_literal_val(&left_sim), get_literal_val(&right_sim)) {
                let folded = match op {
                    ArithOp::Add => a.checked_add(b),
                    ArithOp::Sub => a.checked_sub(b),
                    ArithOp::Mul => a.checked_mul(b),
                    ArithOp::Div => {
                        if b != 0 {
                            Some(a.wrapping_div(b))
                        } else {
                            None
                        }
                    }
                    ArithOp::Mod => {
                        if b != 0 {
                            Some(a.wrapping_rem(b))
                        } else {
                            None
                        }
                    }
                    ArithOp::BitAnd => Some(a & b),
                    ArithOp::BitOr => Some(a | b),
                    ArithOp::BitXor => Some(a ^ b),
                    // Shift counts and the result must retain the full solver width.
                    ArithOp::Shl | ArithOp::Shr => None,
                };
                if let Some(val) = folded {
                    return InvTerm::Literal(val);
                }
            }

            InvTerm::BinOp {
                left: Box::new(left_sim),
                op: op.clone(),
                right: Box::new(right_sim),
            }
        }
        InvTerm::FnCall { name, args } => {
            let args_sim = args
                .iter()
                .map(|arg| simplify_inv_term(arg, constants, false))
                .collect();
            InvTerm::FnCall {
                name: name.clone(),
                args: args_sim,
            }
        }
        _ => term.clone(),
    }
}

fn simplify_invariant_expr(
    expr: &InvariantExpr,
    constants: &HashMap<String, i128>,
) -> InvariantExpr {
    match expr {
        InvariantExpr::Comparison { left, op, right } => InvariantExpr::Comparison {
            left: Box::new(simplify_inv_term(left, constants, false)),
            op: op.clone(),
            right: Box::new(simplify_inv_term(right, constants, false)),
        },
        InvariantExpr::And(a, b) => InvariantExpr::And(
            Box::new(simplify_invariant_expr(a, constants)),
            Box::new(simplify_invariant_expr(b, constants)),
        ),
        InvariantExpr::Or(a, b) => InvariantExpr::Or(
            Box::new(simplify_invariant_expr(a, constants)),
            Box::new(simplify_invariant_expr(b, constants)),
        ),
        InvariantExpr::Not(a) => {
            InvariantExpr::Not(Box::new(simplify_invariant_expr(a, constants)))
        }
        InvariantExpr::Forall { var, domain, body } => InvariantExpr::Forall {
            var: var.clone(),
            domain: Box::new(simplify_inv_term(domain, constants, false)),
            body: {
                let mut scoped = constants.clone();
                scoped.remove(var);
                Box::new(simplify_invariant_expr(body, &scoped))
            },
        },
        InvariantExpr::Exists { var, domain, body } => InvariantExpr::Exists {
            var: var.clone(),
            domain: Box::new(simplify_inv_term(domain, constants, false)),
            body: {
                let mut scoped = constants.clone();
                scoped.remove(var);
                Box::new(simplify_invariant_expr(body, &scoped))
            },
        },
        InvariantExpr::True => InvariantExpr::True,
    }
}

fn simplify_expr(expr: &Expr, constants: &HashMap<String, i128>, in_arith_op: bool) -> Expr {
    match expr {
        Expr::Ident(name) => {
            if in_arith_op {
                if let Some(&val) = constants.get(name) {
                    return Expr::IntLit(val);
                }
            }
            expr.clone()
        }
        Expr::BinOp { left, op, right } => {
            let is_arith = matches!(
                op,
                BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Div
                    | BinOp::Mod
                    | BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr
            );
            let left_sim = simplify_expr(left, constants, is_arith);
            let right_sim = simplify_expr(right, constants, is_arith);

            // Keep division until signedness is known. A shift rounds negative
            // quotients down, and cancelling factors can hide bit-vector overflow.
            // Leave overflow to the 256-bit solver instead of wrapping at i128.
            if let (Some(a), Some(b)) = (
                get_expr_literal_val(&left_sim),
                get_expr_literal_val(&right_sim),
            ) {
                let folded = match op {
                    BinOp::Add => a.checked_add(b),
                    BinOp::Sub => a.checked_sub(b),
                    BinOp::Mul => a.checked_mul(b),
                    BinOp::Div => {
                        if b != 0 {
                            Some(a.wrapping_div(b))
                        } else {
                            None
                        }
                    }
                    BinOp::Mod => {
                        if b != 0 {
                            Some(a.wrapping_rem(b))
                        } else {
                            None
                        }
                    }
                    BinOp::BitAnd => Some(a & b),
                    BinOp::BitOr => Some(a | b),
                    BinOp::BitXor => Some(a ^ b),
                    // Shift counts and the result must retain the full solver width.
                    BinOp::Shl | BinOp::Shr => None,
                    _ => None,
                };
                if let Some(val) = folded {
                    return Expr::IntLit(val);
                }
            }

            Expr::BinOp {
                left: Box::new(left_sim),
                op: op.clone(),
                right: Box::new(right_sim),
            }
        }
        Expr::UnaryOp { op, operand } => {
            let is_arith = *op == UnaryOp::Neg;
            let operand_sim = simplify_expr(operand, constants, is_arith);
            if let Some(val) = get_expr_literal_val(&operand_sim) {
                let folded = match op {
                    UnaryOp::Neg => Some(val.wrapping_neg()),
                    UnaryOp::Not => Some(if val == 0 { 1 } else { 0 }),
                };
                if let Some(v) = folded {
                    return Expr::IntLit(v);
                }
            }
            Expr::UnaryOp {
                op: op.clone(),
                operand: Box::new(operand_sim),
            }
        }
        Expr::FnCall { name, args } => {
            let args_sim = args
                .iter()
                .map(|arg| simplify_expr(arg, constants, false))
                .collect();
            Expr::FnCall {
                name: name.clone(),
                args: args_sim,
            }
        }
        Expr::MethodCall {
            object,
            method,
            args,
        } => Expr::MethodCall {
            object: Box::new(simplify_expr(object, constants, false)),
            method: method.clone(),
            args: args
                .iter()
                .map(|e| simplify_expr(e, constants, false))
                .collect(),
        },
        Expr::FieldAccess { object, field } => Expr::FieldAccess {
            object: Box::new(simplify_expr(object, constants, false)),
            field: field.clone(),
        },
        Expr::Index { object, index } => Expr::Index {
            object: Box::new(simplify_expr(object, constants, false)),
            index: Box::new(simplify_expr(index, constants, false)),
        },
        Expr::If {
            condition,
            then_block,
            else_block,
        } => {
            let cond_sim = simplify_expr(condition, constants, false);
            let then_sim = simplify_block(then_block, constants);
            let else_sim = else_block.as_ref().map(|b| simplify_block(b, constants));
            Expr::If {
                condition: Box::new(cond_sim),
                then_block: then_sim,
                else_block: else_sim,
            }
        }
        Expr::Block(block) => Expr::Block(simplify_block(block, constants)),
        _ => expr.clone(),
    }
}

fn simplify_block(block: &Block, constants: &HashMap<String, i128>) -> Block {
    let stmts_sim = block
        .stmts
        .iter()
        .map(|stmt| simplify_stmt(stmt, constants))
        .collect();
    let expr_sim = block
        .expr
        .as_ref()
        .map(|e| Box::new(simplify_expr(e, constants, false)));
    Block {
        stmts: stmts_sim,
        expr: expr_sim,
    }
}

fn simplify_lvalue(lval: &LValue, constants: &HashMap<String, i128>) -> LValue {
    match lval {
        LValue::Ident(name) => LValue::Ident(name.clone()),
        LValue::FieldAccess { object, field } => LValue::FieldAccess {
            object: object.clone(),
            field: field.clone(),
        },
        LValue::Index { object, indices } => LValue::Index {
            object: object.clone(),
            indices: indices
                .iter()
                .map(|x| simplify_expr(x, constants, false))
                .collect(),
        },
    }
}

fn simplify_stmt(stmt: &Stmt, constants: &HashMap<String, i128>) -> Stmt {
    match stmt {
        Stmt::Let {
            name,
            ty,
            is_mut,
            value,
        } => Stmt::Let {
            name: name.clone(),
            ty: ty.clone(),
            is_mut: *is_mut,
            value: simplify_expr(value, constants, false),
        },
        Stmt::Assign { target, op, value } => Stmt::Assign {
            target: simplify_lvalue(target, constants),
            op: op.clone(),
            value: simplify_expr(value, constants, false),
        },
        Stmt::If {
            condition,
            then_block,
            else_block,
        } => Stmt::If {
            condition: simplify_expr(condition, constants, false),
            then_block: simplify_block(then_block, constants),
            else_block: else_block.as_ref().map(|b| simplify_block(b, constants)),
        },
        Stmt::While {
            condition,
            invariants,
            body,
        } => {
            let invs_sim = invariants
                .iter()
                .map(|inv| Invariant {
                    expr: simplify_invariant_expr(&inv.expr, constants),
                    span: inv.span.clone(),
                })
                .collect();
            Stmt::While {
                condition: simplify_expr(condition, constants, false),
                invariants: invs_sim,
                body: simplify_block(body, constants),
            }
        }
        Stmt::Return(expr) => {
            Stmt::Return(expr.as_ref().map(|e| simplify_expr(e, constants, false)))
        }
        Stmt::Assert { condition, message } => Stmt::Assert {
            condition: simplify_expr(condition, constants, false),
            message: message.clone(),
        },
        Stmt::Emit { event, args } => Stmt::Emit {
            event: event.clone(),
            args: args
                .iter()
                .map(|e| simplify_expr(e, constants, false))
                .collect(),
        },
        Stmt::Ghost { name, ty, value } => Stmt::Ghost {
            name: name.clone(),
            ty: ty.clone(),
            value: simplify_expr(value, constants, false),
        },
        Stmt::Expr(expr) => Stmt::Expr(simplify_expr(expr, constants, false)),
    }
}

fn calculate_struct_sizes(program: &Program) -> HashMap<String, usize> {
    let mut sizes = HashMap::new();
    let mut pending: Vec<&StructDef> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Struct(s) => Some(s),
            _ => None,
        })
        .collect();

    // Fixed-point iteration
    let mut progress = true;
    while progress && !pending.is_empty() {
        progress = false;
        let mut next_pending = Vec::new();
        for s in pending {
            let mut size = 0;
            let mut resolved = true;
            for f in &s.fields {
                if let Some(f_size) = type_size_helper(&f.ty, &sizes) {
                    size += f_size;
                } else {
                    resolved = false;
                    break;
                }
            }
            if resolved {
                sizes.insert(s.name.clone(), size);
                progress = true;
            } else {
                next_pending.push(s);
            }
        }
        pending = next_pending;
    }
    sizes
}

fn type_size_helper(ty: &Type, struct_sizes: &HashMap<String, usize>) -> Option<usize> {
    match ty {
        Type::U8 | Type::I8 | Type::Bool | Type::Unit => Some(1),
        Type::U16 | Type::I16 => Some(2),
        Type::U32 | Type::I32 => Some(4),
        Type::U64 | Type::I64 | Type::Gas => Some(8),
        Type::U128 | Type::I128 => Some(16),
        Type::U256 | Type::Wallet | Type::TxHash => Some(32),
        Type::Address => Some(20),
        Type::Signature => Some(65),
        Type::Named(name) => {
            if name.starts_with('*') {
                Some(8)
            } else {
                struct_sizes.get(name).cloned()
            }
        }
        _ => None, // Dynamic types are not fixed-size
    }
}

fn verifier_type_size(ty: &Type) -> usize {
    // This is for primitive types without struct definitions context.
    // Struct types should be resolved via struct_sizes map which is accessible from BodyEncoding.
    // If not found, return 8 as a safe default or fallback.
    match ty {
        Type::U8 | Type::I8 | Type::Bool | Type::Unit => 1,
        Type::U16 | Type::I16 => 2,
        Type::U32 | Type::I32 => 4,
        Type::U64 | Type::I64 | Type::Gas => 8,
        Type::U128 | Type::I128 => 16,
        Type::U256 | Type::Wallet | Type::TxHash => 32,
        Type::Address => 20,
        Type::Signature => 65,
        Type::Named(_) => 8,
        _ => 8,
    }
}

fn format_type_for_verifier(ty: &Type) -> String {
    match ty {
        Type::U8 => "u8".into(),
        Type::U16 => "u16".into(),
        Type::U32 => "u32".into(),
        Type::U64 => "u64".into(),
        Type::U128 => "u128".into(),
        Type::U256 => "u256".into(),
        Type::I8 => "i8".into(),
        Type::I16 => "i16".into(),
        Type::I32 => "i32".into(),
        Type::I64 => "i64".into(),
        Type::I128 => "i128".into(),
        Type::Bool => "bool".into(),
        Type::Address => "Address".into(),
        Type::String => "String".into(),
        Type::Unit => "()".into(),
        Type::Wallet => "Wallet".into(),
        Type::Signature => "Signature".into(),
        Type::TxHash => "TxHash".into(),
        Type::Gas => "Gas".into(),
        Type::Array(t) => format!("[{}]", format_type_for_verifier(t)),
        Type::Map(k, v) => format!(
            "Map<{}, {}>",
            format_type_for_verifier(k),
            format_type_for_verifier(v)
        ),
        Type::Option(t) => format!("Option<{}>", format_type_for_verifier(t)),
        Type::Result(t, e) => format!(
            "Result<{}, {}>",
            format_type_for_verifier(t),
            format_type_for_verifier(e)
        ),
        Type::Arena(size) => format!("Arena<{}>", size),
        Type::Named(n) => n.clone(),
    }
}

fn process_alloc_side_effects<'ctx>(
    expr: &Expr,
    ctx: &'ctx Context,
    solver: &Solver<'ctx>,
    encoding: &mut BodyEncoding<'ctx>,
) {
    match expr {
        Expr::Alloc { arena, value } => {
            process_alloc_side_effects(arena, ctx, solver, encoding);
            process_alloc_side_effects(value, ctx, solver, encoding);

            let arena_name = match arena.as_ref() {
                Expr::Ident(n) => n.trim().to_string(),
                _ => return,
            };

            let capacity = match encoding.var_types.get(&arena_name) {
                Some(Type::Arena(cap)) => *cap as i64,
                _ => return,
            };

            let value_ty = infer_expr_type_for_verifier(value, &encoding.var_types);
            let size = match value_ty {
                Some(Type::Named(name)) if encoding.struct_sizes.contains_key(&name) => *encoding
                    .struct_sizes
                    .get(&name)
                    .expect("Struct size must be present after verification registration")
                    as i64,
                Some(ty) => verifier_type_size(&ty) as i64,
                None => return,
            };
            let aligned_size = (size + 7) & !7;

            let offset_var_name = format!("{}_offset", arena_name);
            let current_offset = match encoding.current_vars.get(&offset_var_name).cloned() {
                Some(val) => val,
                None => return,
            };

            let size_bv = BV::from_i64(ctx, aligned_size, SOLVER_BV_WIDTH);
            let cap_bv = BV::from_i64(ctx, capacity, SOLVER_BV_WIDTH);
            let new_offset = current_offset.bvadd(&size_bv);
            solver.push();
            solver.assert(&encoding.path);
            solver.assert(&new_offset.bvugt(&cap_bv));
            match solver.check() {
                SatResult::Sat => {
                    encoding.failures.push(format!(
                        "Arena allocation on '{}' can exceed capacity (potential OOM)",
                        arena_name
                    ));
                }
                SatResult::Unknown => {
                    encoding.failures.push(format!(
                        "Arena allocation limit verification on '{}' is undecidable",
                        arena_name
                    ));
                }
                SatResult::Unsat => {}
            }
            solver.pop(1);
            solver.assert(&encoding.path.implies(&new_offset.bvule(&cap_bv)));

            let ssa_var = encoding.fresh_bv(ctx, &format!("{}_offset_ssa", arena_name));
            solver.assert(&ssa_var._eq(&new_offset));

            encoding
                .current_vars
                .insert(offset_var_name.clone(), ssa_var);
            encoding.modified.insert(offset_var_name);
        }
        Expr::BinOp { left, right, .. } => {
            process_alloc_side_effects(left, ctx, solver, encoding);
            process_alloc_side_effects(right, ctx, solver, encoding);
        }
        Expr::UnaryOp { operand, .. } => {
            process_alloc_side_effects(operand, ctx, solver, encoding);
        }
        Expr::FnCall { args, .. } => {
            for arg in args {
                process_alloc_side_effects(arg, ctx, solver, encoding);
            }
        }
        Expr::MethodCall { object, args, .. } => {
            process_alloc_side_effects(object, ctx, solver, encoding);
            for arg in args {
                process_alloc_side_effects(arg, ctx, solver, encoding);
            }
        }
        Expr::FieldAccess { object, .. } => {
            process_alloc_side_effects(object, ctx, solver, encoding);
        }
        Expr::Index { object, index } => {
            process_alloc_side_effects(object, ctx, solver, encoding);
            process_alloc_side_effects(index, ctx, solver, encoding);
        }
        Expr::If { condition, .. } => {
            process_alloc_side_effects(condition, ctx, solver, encoding);
        }
        _ => {}
    }
}
