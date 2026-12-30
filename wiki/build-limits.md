# Build limits

Load this when changing what one `rest::build` may convert or copy: `nodes`, `inspect`, `export`, `bundle`, the preview, `compare` and `variables <node>` all go through it. `variables` without a node, and its token export, build no document but share the limits below on the file's variables. Decoding limits and layer depth are in [parsing](parsing.md).

The file stores a style's paints or effects, or a component's layers, once, but a build copies them: into every layer, used text range, used vector region (rendering only) and section around an exported one (`_r.sectionFills`) that links the style (effects: into every layer), and into every instance of the component. The decoded-item limit counts them once, so before #313 and #318 files of 1 to 14 KB took MCP past 10 GB.

`rest::Limits` bounds one build:

| Limit | Counted in | Default | Largest in 17 local files, each built whole |
|---|---|---:|---:|
| `style_copies`: paints and effects copied from linked styles | `kiwi_bytes` | 128 MiB | 6 MB |
| `layer`: stored fields of one layer | `kiwi_bytes` | 128 MiB | 1 MB |
| `held`: what the build holds at once: layers, instance expansion, variables | `heap_bytes` | 2 GiB | 833 MB, or 1,687 MB with render input |
| `expand_work`: steps expanding instances | `Bounds::work` | 128 million | 11.7 million |
| `expand_bytes`: bytes copied while expanding | `Bounds::bytes` | 4 GiB | 676 MB |
| `mode_values`: mode values read to list variables | entries | 10 million | 170, listing a whole file |

Past a limit the build stops and the item fails with `parse_budget_exceeded`, like a too-deep one: MCP keeps serving and `--frames` reports the item and continues. Pi, OpenCode and OMP receive that MCP error through their discovered tools and need no change. `nodes --compact` keeps its own, lower expansion limits.

- `kiwi_bytes` estimates the stored fields, `heap_bytes` the memory of the JSON built from them. Do not bound the sum over all layers in `kiwi_bytes`: an empty paint is 48 bytes there and about 700 in memory, so the largest real file (450 MB) and a file that needs 10 GB (686 MB) are too close.
- Copy a style's paints or effects with `Builder::style_copy`, which charges them before `to_json`. Read any other stored node or value with `Builder::stored` or `read`, or call `fits` first when a helper converts it, even for one field: they check the layer limit and measure a large value against what is left of `held`. Check only what is converted: measuring the whole frame around a component once per instance took minutes and refused files that build in 200 MB.
- Count what a build keeps with `Builder::hold`, and `release` it when it is dropped. A finished node counts whole; its stored fields, and those of the selected layer's parent, count until its children are done. The variables count for the whole build.
- While its layers expand, a nested instance keeps a copy of all overrides around it (`Expander::hold_patches`), also those that match no layer. `Expander::spend_held` refuses a copy before it is made when the most it could take (`HEAP_PER_BYTE` times the estimate, twice for plain strings) is more than what is left. A component's text counts only where a property can set it and the instance assigns one.
- Only `inspect --images` and bundles build a whole file with render input (`_r`); the largest single page takes 367 MB that way. So `held` leaves the largest known file 1.27 times its size there and 2.6 times elsewhere: measure both before lowering it.
- The limits are per build and no memory cap. A layer is counted once it is built, and text output comes on top: crafted files were refused at up to 2.7 GB, and those just under a limit peaked at 4.1 GB, or 7.7 GB when a `variables` listing is almost all text, since the CLI and MCP copy the finished text. Bundle workers build at the same time.
- `kiwi_bytes` counts a byte array at four bytes per byte, since `to_json` writes a `hash` field out in hex. Other byte fields become a short text with their length, so a layer holding over 32 MiB of them is refused although its JSON is small.
- What is read and dropped, such as a component's property definitions, is measured but not counted. The names of the linked styles and components that a result lists are not counted.
- A node over the layer limit also fails the nodes that need it: its children, instances of it, and every node of the file for a variable.
- `compare` expands under the same limits with `rest::expand_every`, which also expands instances whose stored children REST output uses instead.
- `variables` in every form counts, as `held`, all variables of the file (a library's twice, under its id and its key) and then what it lists. A file stores a library variable once, but every id with another version of its key falls back to it and lists a copy: 17 KB took MCP past 10 GB. A listed value counts at the size of its JSON text when that is larger: a control character is one byte in memory and six there. Such ids also read the same values again without output growing, so `mode_values` bounds that; a file that stores 1.2 million values is already over the decoded-item limit, unless they are empty. A document counts too while its variables are listed. Past the limit while listing, the error names the listed variables and a smaller node helps, except for a token export, which reads a whole collection or all local variables.
- Many collections can extend one, and each keeps and lists the id of what it extends (`Vars::extends`, `extendedCollections`), so those ids count too: a 1 MB library key in 6 KB took 3.8 GB.
- Look a reference up with `Copies` when listing many: `rest::copies` orders all copies of a key each time, and one key can name as many as the file has nodes.

Tests: `listing_variables_stops_at_its_limits` (in `src/variables.rs`) checks both limits on what is read and listed; `a_build_stops_at_its_limits_before_it_copies` checks each copy site exactly at and one byte under a low limit; `a_build_counts_what_all_its_layers_and_instances_hold` and `a_build_counts_the_fields_the_expansion_and_the_text_rows_it_holds` find the least `held` a scope needs; `a_build_counts_the_overrides_the_variables_and_the_surroundings_it_keeps` covers the rest of `held`; `every_stored_node_a_build_reads_is_measured_first` covers what is read and dropped; `an_expansion_stops_at_its_limits` uses components that would expand to 2^60 layers; `an_oversized_linked_style_is_a_tool_error_and_mcp_keeps_serving` runs the tools at the default limits.
