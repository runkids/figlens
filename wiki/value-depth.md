# Value depth

Load this when changing the value depth ceiling, the Kiwi decoder or a walk that recurses over a decoded value. The other ceilings are in [parsing](parsing.md).

Preflight, `Value::decode`, `to_json`, the size estimates and the drop of a value all recurse once per level, so the ceiling must stay below the stack of the smallest thread: 1 MiB, Windows' main thread. A prototype expression is what nests: each one takes four levels (variable data, its value, the expression, its arguments), inside ten levels that end at the last number. `(1 + 1) + 1` is two of them.

Measured on 2026-12-31 on generated files, Linux x86-64 (glibc), Rust 1.97.1, a build of `fd7df58` with no ceiling, by bisecting the stack overflow of `tree`, `node`, `nodes`, `diff`, `search` and `bundle` under `ulimit -s`. The commands agree within 2%, because the decode is the deepest recursion of all of them:

| Shape of the value | Release, 1 MiB | Debug, 2 MiB (a test thread) |
|---|---:|---:|
| A prototype expression | about 2,000 levels | about 470 levels |
| Messages in messages, or alternating with structs (the worst found) | about 1,500 levels | about 355 levels |

384 levels take 93 expressions, above the 87 that a report of a real design gives (#301), and a quarter of the smallest release stack for the worst shape. A debug build can abort on that shape below the ceiling, so its test runs on an 8 MiB thread, and the MCP test nests lists, which take less. On arm64 a debug build needs about 1.8 MiB for 93 expressions, so that test runs on an 8 MiB thread too. Measure again before you raise the ceiling. `serde_json` reads at most 128 levels, so a stored value that is parsed again needs its own bound, as `FIELD_DEPTH` in `src/search/diff.rs`. Not measured: a Windows or a musl binary, and a real design with a long expression.
