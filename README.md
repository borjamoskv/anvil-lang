# anvil-lang

[![Anvil CI](https://github.com/borjamoskv/anvil-lang/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/borjamoskv/anvil-lang/actions/workflows/ci.yml)
[Rust 2024 · minimum Rust 1.94](Cargo.toml) · [Component licensing](#component-licensing)

Anvil is an experimental systems language for expressing and checking contracts. The Rust compiler parses `.anv` programs and uses Z3 to check verification conditions. The [Lean project](Anvil.lean) contains separate formal models and proofs. A successful solver run covers the obligations encoded for that run. It does not certify the entire compiler, runtime or deployment.

**Licensing:** This repository has an MIT `LICENSE` and a separate `SOVEREIGN_LICENSE.md` describing component-specific terms. See [Component licensing](#component-licensing); do not infer the terms of every component from GitHub's MIT label.

## Quickstart

Install Rust 1.94 or newer, Python 3.10 or newer, Z3 and SQLite development headers, Clang and LLVM. The Lean checks also require Elan and the [pinned Lean toolchain](lean-toolchain). Run the following from the repository root.

```sh
scripts/ci-full.sh --list
scripts/ci-quick.sh
tools/smoke.sh
```

## Try a contract

With the prerequisites above installed, save this as `case.anv` in the repository root:

```text
fn f(x:u64)->u64 where { x == 0, result' == 1 } { if x == 0 {return 1;} return 2;}
```

Run:

```sh
cargo run --bin anvil -- check --json case.anv
```

The precondition restricts the claim to `x == 0`; on that path the result is 1. The repository's [test](tests/p0_semantics.rs) expects JSON fields `"status": "VERIFIED"` and `"all_verified": true`, with exit code 0.

Now replace the contents of `case.anv` with:

```text
fn f(x:u64)->u64 where { result' == 2 } { if x == 0 {return 1;} return 2;}
```

Run the same command again. The postcondition now claims 2 for every input, but `x == 0` returns 1. The test expects `"status": "REJECTED"`, `"all_verified": false`, and exit code 1. These are selected fields, not a full output transcript. A rejection should be investigated rather than treated as proof that every other property is wrong.

## Source map

| Area | Entry points |
| --- | --- |
| Grammar, parser and AST | [Grammar](src/core/grammar.pest), [parser](src/core/parser.rs), [AST](src/core/ast.rs) |
| Type checking | [Type checker](src/core/typechecker.rs) |
| CLI inspection | [Check](src/cli/check.rs), [AST](src/cli/ast.rs) |
| Contract verification | [Verifier](src/engine/verifier.rs) |
| Code generation | [Code generation](src/engine/codegen.rs), [LLVM IR](src/engine/llvm_ir.rs) |
| Formal models | [Lean modules](Anvil), [axiom audit](Anvil/AuditAxioms.lean) |

## Local checks and phased CI

Run from the repository checkout. The scripts resolve the workspace from their own location. Cargo uses `target/`, shared by Anvil and `proof-market`, with one build job and no debug symbols or incremental compilation in dev/test profiles. `CARGO_TARGET_DIR` and the other Cargo environment variables remain overridable. On Apple Silicon, the default native paths use Homebrew's stable `opt/z3` and `opt/sqlite` links. Linux CI supplies its system library paths through environment variables.

```sh
scripts/ci-full.sh
scripts/ci-full.sh --phase market-http
scripts/ci-full.sh --phase integration-soundness
scripts/ci-full.sh --from release-anvil
```

An unfiltered run executes all phases. Selected phases include their build prerequisites. Integration tests are discovered from Cargo's compiled test executable and run once each in exact-name batches, including unfamiliar names. `--batch-size` controls the maximum tests per process (eight by default).

Each run preserves output, timing, peak RSS measured with `wait4` on macOS/Linux, and exit codes in `cache/ci/`. `summary.json` identifies the last phase and overall result, while `events.jsonl` records each command's start and completion. An unfinished `running` entry means the process did not report completion. SIGKILL and SIGTERM are reported separately. A signal alone does not establish memory exhaustion. Set `ANVIL_CI_LOG_DIR` to store logs elsewhere. SaaS logs are retained and the server is stopped after the health check.

Use `scripts/clean-builds.sh --dry-run` to inspect package-scoped cleanup when needed. Cache cleanup is not required before normal checks.

## Component licensing

This repository contains two licensing documents. [LICENSE](LICENSE) contains the MIT text. [SOVEREIGN_LICENSE.md](SOVEREIGN_LICENSE.md) distinguishes between components as follows.

| Section | Components described in the document | Stated terms |
| --- | --- | --- |
| 2 | PEG grammar, parser and AST, static type checker, inspection CLI | MIT |
| 3 | Z3 integration, proof certificate generation, JIT backend and tensor optimizers | Restricted use |
| 4 | Proof market and production backend | Additional conditions |

Some paths in the component document predate the current source layout. The source map above is for navigation only. If a file combines components or falls outside the listed categories, confirm its scope with the maintainer before redistribution. This summary does not amend either document.

The root Cargo package excludes the independent Agents.Archi prototype and local mail automation scripts from its distribution manifest. Those files remain in the checkout. Before packaging, run `python3 tests/test_package_contents.py` from the repository root with Cargo available. This checks the actual file list, including both licensing documents, the parser grammar and the embedded front end.

See [SECURITY.md](SECURITY.md) for reporting and [CONTRIBUTING.md](CONTRIBUTING.md) for contribution guidelines.
