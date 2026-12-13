# Getting Started with Anvil

This guide walks you through installing Anvil, verifying your first program, and understanding the output.

## Prerequisites

- **Rust** ≥ 1.94 ([Install Rust](https://rustup.rs/))
- **Z3 SMT Solver** ≥ 4.8 (see [Z3 Installation Guide](z3-installation.md))

## Installation

### From Source

```bash
# Clone the repository
git clone https://github.com/borjamoskv/anvil-lang.git
cd anvil-lang

# Build
cargo build --release

# Verify the installation
./target/release/anvil --version
```

### Add to PATH (optional)

```bash
# Add to your shell profile
export PATH="$PATH:/path/to/anvil-lang/target/release"
```

## Your First Verification

### 1. Check the Hello World example

```bash
anvil check examples/hello.anv
```

Expected output:

```
  ╔═══════════════════════════════════════════╗
  ║   ▄▀█ ███▄ █ █ █ █ █   █                 ║
  ║   █▀█ █  ▀██ ▀▄▀ █ █▄▄ █▄▄    v0.5      ║
  ║   Where trust doesn't compile.            ║
  ╚═══════════════════════════════════════════╝

  → Parsing examples/hello.anv...
  ✓ Parsed: 1 functions, 3 invariants
  ✓ 2 type constraints registered for Z3
  → Verifying with Z3...

╔══════════════════════════════════════════════════╗
║         ANVIL VERIFICATION REPORT                ║
╚══════════════════════════════════════════════════╝

  ✓ add — 2 preconditions, 1 postconditions verified (3 invariants) in X.XXXms
    🔐 proof: abcdef0123456789…12345678

  █ All 1/1 postconditions proven. Zero trust required.
```

### 2. Understand the output

- **✓ PROVEN** means Z3 mathematically proved the invariants are satisfied
- **✗ REJECTED** means Z3 found a counterexample — your code has a bug
- **🔐 proof hash** is a SHA3-256 cryptographic anchor of the Z3 assertion set

### 3. Try a failing example

Create `bad.anv`:

```anvil
fn broken_transfer(mut balance: u64, amount: u64) -> u64
    where {
        amount > 0,
        balance >= amount,
        balance' == balance + amount  // BUG: should be balance - amount
    }
{
    balance -= amount;
    return balance;
}
```

```bash
anvil check bad.anv
```

Z3 will find a counterexample proving the postcondition is violated.

## Writing Invariants

### Operator precedence

The function body and its numeric contract terms use the same precedence.
For example, `2 + 3 * 4` yields `14`. Write `(2 + 3) * 4` to get `20`.

From highest to lowest, binary operators group as follows.

1. `*`, `/`, `%`
2. `+`, `-`
3. `<<`, `>>`
4. `&`
5. `^`
6. `|`
7. `==`, `!=`, `<`, `<=`, `>`, `>=`
8. `&&`
9. `||`

Operators at the same level group from the left, except for comparisons.
Write both bounds explicitly as `0 < x' && x' < 5`. A chain such as
`0 < x' < 5` produces a parse error at the second comparison.

```anvil
fn scale(mut x: u64) -> u64
    where { x == 2, x' == x + 3 * 4, x' == 14 }
{
    x = x + 3 * 4;
    return x;
}
```

When updating older programs, review expressions that mix operators.
Use `anvil ast <file>` to inspect grouping and rerun `anvil check <file>`
after adding any parentheses needed to preserve the intended result.

### Preconditions (input constraints)

```anvil
fn safe_div(a: u64, b: u64) -> u64
    where {
        b > 0,           // Precondition: no division by zero
        result' == a / b      // Postcondition: result is the quotient
    }
{ return a / b; }
```

### Postconditions (output guarantees)

Use the `'` (prime) notation to refer to the post-state value:

- `a` = value of `a` before the function
- `a'` = value of `a` after the function

```anvil
fn identity(x: u64) -> u64
    where { forall i in x: i < x, result' == x }
{
    return x;
}
```

### Contract-level invariants

```anvil
contract Token {
    state {
        total_supply: u64,
        balance_a: u64,
        balance_b: u64,
    }

    invariant {
        balance_a + balance_b == total_supply
    }

    fn transfer(amount: u64) -> u64
        where {
            amount <= balance_a,
            balance_a' == balance_a - amount,
            balance_b' == balance_b + amount
        }
    {
        balance_a -= amount;
        balance_b += amount;
        return balance_b;
    }
}
```

### Quantifiers

`forall i in n` and `exists i in n` bind an index in the half-open interval
`[0, n)`. A nonpositive upper bound gives an empty range. Universal claims
then hold and existential claims fail. Use `result'` for the return value.
The verifier resolves the bound before introducing the local index.

### Typed maps

```anvil
fn save(mut m: Map<u16, Map<u256, u256>>, k: u16, j: u256, v: u256) -> u256
    where { m'[k][j] == v, result' == v }
{
    m[k][j] = v;
    return m[k][j];
}
```

A missing path reads as zero, false, an empty string or an empty array.
A write creates the path. Keys and values can be integers, booleans,
addresses, UTF-8 strings or variable-length arrays. Arithmetic, bitwise
and shift updates apply to numeric values. Use one index per level.
In specifications, `m[k]` reads the
initial state and `m'[k]` reads the final state. A parameter can contain
arbitrary entries. A new local map starts empty.

```anvil
fn local(k: u64) -> u256
    where { result' == 15 }
{
    let mut m: Map<u64, u256> = Map();
    m[k] += 5;
    m[k] *= 3;
    return m[k];
}
```

Pass a map by name. Each mutable argument needs exclusive access.
Rust uses nested `HashMap` values with shared or mutable references. LLVM
takes a pointer to `{ptr, i64, i64}` holding entries, length and capacity.
Initialize it to zero for an empty map. Each entry is an LLVM struct with
one field per key followed by the value. The example uses
`{i16, i256, i256}`. The entry layout follows the target's alignment rules.

A caller can also supply a valid buffer of unique key paths with length at
most capacity. Leave bit 63 of capacity clear for borrowed storage. Growth
copies the entries to a larger allocation and sets bit 63 to mark ownership.
Read the descriptor again after writes. For fixed-width entries, free the
current entries pointer once if that bit is set. For entries containing
sequences use the release function described below. ANVIL handles local
map cleanup. Allocation failure and impossible allocation sizes trap.

#### Strings and variable-length arrays

```anvil
fn remember(mut names: Map<[u8], String>, key: [u8], name: String) -> String
    where { names'[key] == name, result' == name }
{
    names[key] = name;
    return names[key];
}
```

`String` and `[T]` work as keys or values. Arrays can themselves contain
arrays and strings. Literals such as `[1, 0, 2]`, `[]` and `["ab", "c"]`
use the declared element type. You can build keys and values from parameters,
locals, other arrays, function results and map reads. For example, the
following stores a byte and its successor under a two-byte key.

```anvil
fn save(mut m: Map<[u8], [u8]>, k: u8, x: u8) -> [u8]
    where { m'[[k, 0]] == [x, x + 1], result' == [x, x + 1] }
{
    m[[k, 0]] = [x, x + 1];
    return m[[k, 0]];
}
```

Each element is evaluated once, left to right. A runtime element determines
the width. Other runtime elements must have the same type, and literals must
fit it. The integer operators `+`, `-`, `*`, `/`, `%`, `&`, `|` and `^` preserve this
width. For instance, passing 255 as `x` stores `[255, 0]`. Signed negation and
boolean negation are supported too.

```anvil
fn split(x: u8, y: u8) -> [u8]
    where { y != 0, result' == [x / y, x % y] }
{
    [x / y, x % y]
}
```

Division truncates toward zero. The remainder has the sign of the dividend.
For the minimum signed integer divided by −1 the quotient wraps to the
minimum and the remainder is zero. The verifier must prove a nonzero
divisor after wrapping on each path that evaluates the operation.
For example, `[y == 0 || x / y > 0, y != 0 && x % y == 0]` is safe even
at `y = 0` because `||` and `&&` short-circuit.

`<<` and `>>` retain the left operand's width. The count can have a different
integer type. Negative counts and counts at least as large as the width
yield zero, except that a right shift of a negative value yields −1.
Right shifts of signed integers extend the sign bit. Literal shifts such as
`1 << 8` are evaluated before matching them to a runtime sibling.

Comparisons produce `[bool]` when used as array elements. Ordered comparisons
use the signedness of the operands. Booleans and sequences support `==` and
`!=`. An array in a specification can use local function calls and read map
snapshots. `m[k]` reads the initial value and `m'[k]` reads the final value.
The apostrophe inside `[x']` refers to the post-state of `x`. Calls must meet
their preconditions. Pass mutable maps only in executable code.

An empty array without a declared
element type defaults to `[u8]`. Two sequences of the same type compare
equal when their lengths and contents match, including embedded zeros.
Strings use the original UTF-8 bytes without Unicode normalization.
Only equality, inequality and plain assignment are defined for sequences.
A read returns a value independent of later writes.

Rust uses `String` and `Vec<T>`. The LLVM ABI uses
`%anvil.seq = type {ptr, i64, i1}` for data, byte count and ownership.
Pass a borrowed buffer with the last field false. The empty sequence can be
`zeroinitializer`. Supply well-formed UTF-8 for strings. Array data contains
consecutive elements, with integers in little-endian order at the declared
width, one byte per boolean and 20 bytes in written order per address.
Each nested string or array has an eight-byte little-endian byte count
immediately before its payload. The outer byte count comes from the
descriptor. Nested map paths still have a separate field per key.

In LLVM, call `@anvil.seq.drop` once for a returned sequence. Use
`@anvil.release.seq.seq(ptr %map)` to dispose of the map in the example.
The generated release name lists the LLVM types of the key path and value
in order, with `seq` for each sequence. It releases owned payloads and
storage and resets the descriptor. Keep borrowed entry buffers valid while
in use. The caller retains ownership of borrowed storage.

### Native 256-bit words

```anvil
fn wide(x: u256, n: u64) -> u256
    where { result' == (x * n) + 1 }
{
    return (x * n) + 1;
}
```

Run `anvil build wide.anv -t rust` or `anvil build wide.anv -t llvm`.
The legacy `--wide-integers` flag remains accepted. Rust uses
`U256([u64; 4])` with the least significant limb first. LLVM uses `i256`.
Narrower unsigned integers widen without losing high bits. Addition,
subtraction and multiplication wrap modulo 2²⁵⁶. Division and remainder
require a provably nonzero divisor, for example `where { y > 0 }`.
Comparisons are unsigned. Bitwise AND, OR, XOR and logical shifts operate on
all 256 bits. Shifts by 256 or more produce zero.

## CLI Commands

| Command | Description |
|---|---|
| `anvil check <file>` | Parse, type-check, and verify |
| `anvil check --json <file>` | Emit schema v1 JSON for automation |
| `anvil build <file> -o <out>` | Compile to Rust (only if verified) |
| `anvil build <file> -o <out> -t llvm` | Compile to LLVM IR |
| `anvil ast <file>` | Dump AST as JSON |
| `anvil lsp` | Start Language Server Protocol |
| `anvil saas --port 3000` | Start Proof Market SaaS API |

## JSON Output for Automation

Use `--json` when a script, CI job, API sidecar, or frontend needs stable machine-readable verification results:

```bash
anvil check --json examples/hello.anv
```

The output uses schema version `anvil.check.v1`. Read `status` and `ok` first:

| Status | Meaning |
|---|---|
| `VERIFIED` | All functions verified; exit code `0` |
| `REJECTED` | A proof failed or a counterexample was found; exit code `1` |
| `PARSE_ERROR` | Source could not be parsed; exit code `1` |
| `TYPE_ERROR` | Source failed type checking; exit code `1` |
| `IO_ERROR` | The input file could not be read; exit code `1` |
| `Z3_RESOURCE_EXHAUSTED` | Z3 returned unknown or exhausted resources; exit code `1` |

Recommended fields:

| Consumer | Fields |
|---|---|
| CI | `ok`, `status`, `summary.errors_total`, `summary.counterexamples_total`, `duration_ms` |
| API | `schema_version`, `anvil_version`, `file`, `timeout_ms`, `proof_hash`, `errors`, `warnings` |
| Frontend | `message`, `results[].fn_name`, `results[].status`, `counterexamples[].lines`, `durations` |

See the [SaaS Guide](saas-guide.md#anvil-check---json-schema-v1) for the full schema shape.

## Structured Logging

Anvil uses `tracing` for structured logging. Control verbosity with `RUST_LOG`:

```bash
# Default (info level)
anvil check examples/hello.anv

# Debug level (shows type constraints, solver details)
RUST_LOG=debug anvil check examples/hello.anv

# Trace level (maximum detail)
RUST_LOG=trace anvil check examples/hello.anv
```

## Next Steps

- Browse [examples/](../examples/) for more verification patterns
- Read the [SaaS Guide](saas-guide.md) to run the Proof Market API
- See [CONTRIBUTING.md](../CONTRIBUTING.md) to contribute
