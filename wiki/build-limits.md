# Build limits

Load this when changing what one `rest::build` may convert or copy: `nodes`, `inspect`, `export`, `bundle`, the preview, `compare` and `variables <node>` all go through it. Decoding limits and layer depth are in [parsing](parsing.md).

A style's paints are stored once, but every layer, used text range, used vector region (rendering only) and section around an exported one (`_r.sectionFills`, its backdrop) that links the style takes a copy. The decoded-item limit counts them once: before #313 a 12 KB file took MCP past 10 GB.

`rest::Limits` bounds both of these before they are converted, in `expand::kiwi_bytes`:

| Limit | Default | Largest in 15 local files, each built whole |
|---|---:|---:|
| Paints copied from linked styles, all layers together | 128 MiB | 6 MB |
| Stored fields of one layer | 128 MiB | 1 MB |

Past a limit the build stops and the item fails with `parse_budget_exceeded`, like a too-deep one: MCP keeps serving and `--frames` reports the item and continues. Pi, OpenCode and OMP receive that MCP error through their discovered tools and need no change.

- Charge every new copy of a style's paints with `Builder::charge` before `to_json`, and read a whole stored layer with `Builder::stored`.
- The limits are an estimate, not a memory cap. JSON takes up to about 30 times the estimate, so crafted files just under a limit peaked at 1.5 to 4 GB.
- `kiwi_bytes` counts a byte array at four bytes per byte, since `to_json` writes a `hash` field out in hex. Other byte fields become a short text with their length, so a layer holding over 32 MiB of them is refused although its JSON is small.
- Not counted, and able to pass 10 GB in `inspect` with crafted files: the stored fields of all layers together (six layers of 2.5 million empty paints), and what instances copy from their main component (4,096 instances of a layer with 2,048 paints). Text style fields are not counted either.

Tests: `a_build_stops_at_its_limits_before_it_copies` checks each copy site exactly at and one byte under a low limit; `an_oversized_linked_style_is_a_tool_error_and_mcp_keeps_serving` runs the tools at the default limits.
