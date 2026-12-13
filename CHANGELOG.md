# Changelog

## [0.7.0]

Building from source now requires Rust 1.94 or newer. This release updates the Z3 and SQLite bindings and keeps a separate solver context and timeout for each function.

- Build variable-length arrays from expressions, function results and map reads. Use strings and nested arrays as map keys or values.
- Use division, remainder, shifts and comparisons in array elements. The verifier checks divisors on the paths where they are evaluated.
- Compare initial and final map values in specifications and verify local function calls against their preconditions.
- Preserve full-width unsigned integers and signed arithmetic across verification, Rust and LLVM.

See the [language guide](https://github.com/borjamoskv/anvil-lang/blob/v0.7.0/docs/getting-started.md) for examples. ANVIL is experimental. A successful check covers the encoded obligations for that program.
