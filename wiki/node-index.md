# Node index

Load this when changing `Document::node_index` or building a scoped decode on it. General measuring rules are in the `performance` topic, and the budgets that the index keeps are in `parsing`.

## What it is

`Document::node_index` walks the message under the preflight's budgets and accepts the same input. It keeps the byte range, guid, parent, position, type and key of each node, and the byte range of each blob. A record without an id is left out: nothing can look it up, and a crafted 17 KB file with 16.7 million of them took 1,846 MiB instead of 59 when each had an entry. The CLI `nodes` command uses it, with every option. The other commands and MCP decode the whole message.

## Lazy tree

`Tree::lazy(&document.lazy_nodes()?)` has the ids, parents and children of the whole file from the index. It decodes a node or a blob the first time something looks it up, and keeps it. So a lookup cannot miss what is in the file, and no list of fields to follow exists. `Nodes::decode_all` decodes every node: complete, but as large as `Tree::new`, and up to 20% slower. Do not call it from code that `nodes` reaches. A walk of `keys()` that reads each node costs the same: `src/clipboard.rs` does it, because a paste needs all its nodes.

Two readers need more than lookups:

- `Nodes::file_wide` gives the nodes with a field of `parse::FILE_WIDE`: a style is found by its key, and dev statuses and annotation categories are lists in other nodes. To collect another field from every node, add it to that list. The decoded tree filters by the same list, so a forgotten field fails in both and not only in the lazy one.
- `Nodes::kind` gives the type from the index, so finding the variables of a page does not decode its screens.

## Measurements (2026-12-28, #273)

Measure with `scripts/probe-node-index.rs`, one mode for each process:

```sh
docker compose run --rm dev cargo build --release --locked --example node-index-probe
docker compose run --rm dev target/release/examples/node-index-probe <file.fig> open|index|decode|check|same
docker compose run --rm dev target/release/examples/node-index-probe <file.fig> eager|lazy <node>...
```

- Source: commit `360574f`, `--release --locked`, Rust 1.97.1. Probe SHA-256: `d7fcc0f86337b696d3781cbcef68c0717933982a33c0860c382bb95cb4527921`.
- Image: built from the repository's `Dockerfile`, ID `sha256:5233168fcd74ded5ef5cd6ad05670cda7ac5df5006f91b3885e091348ec67f1d`, Linux x86_64.
- Limits: the container had 4 CPU and 1.5 GiB. The machine has 7.5 GiB, shared with other programs.
- Input: public Figma Community files. Medians of five fresh processes, OS page cache not flushed.

| File | Nodes | Open (ms) | Index (ms) | Preflight and decode (ms) | Size of the index | Peak RSS: open and index | Peak RSS: decode |
|---|---:|---:|---:|---:|---:|---:|---:|
| Auto layout playground | 7,596 | 39 | 44 | 272 | 0.6 MiB | 14 MiB | 187 MiB |
| Simple Design System | 9,586 | 91 | 82 | 458 | 1.1 MiB | 29 MiB | 354 MiB |
| Material 3 Design Kit | 87,237 | 188 | 440 | not run | 9.0 MiB | 62 MiB | not run |

The index is not free: its size is the entries plus their keys, as the probe prints it. The peak RSS hides it, because opening the file needs more and frees it before the index runs. The decode columns do not include `Tree::new`. The index repeats the preflight's walk.

`eager` and `lazy` measure `nodes` for the ids that follow, and `same` compares both for every child of every page, each in a lazy tree of its own.

The CLI `nodes` command on 2026-12-29: `main` at `b80593d` (binary SHA-256 `26494977…`) against the lazy tree on it (`25ba591d…`). Same machine, image and container limits, medians of five fresh processes that alternate, whole process:

| `nodes` | Time, full → lazy | Peak RSS, full → lazy |
|---|---:|---:|
| Simple Design System, one screen (`321:9427`) | 346 → 173 ms | 175 → 73 MiB |
| Simple Design System, a small page (`7809:18808`) | 293 → 117 ms | 154 → 45 MiB |
| Auto layout playground, a page of 10 MB of JSON (`1620:1097`) | 656 → 610 ms | 193 → 160 MiB |
| Material 3 Design Kit, one screen (`49823:12508`) | not run → 509 ms | not run → 146 MiB |

At `f5f1bf7`, `same` found equal JSON for the 1,301 page children of Simple Design System and the 282 of the playground. Material 3 was not compared, because its full decode does not fit in that machine.

## Correctness

`check` found the same guid, parent, type and key as the full decode for every node of the first two files. Material 3 was not fully decoded, because it does not fit in the memory of that machine. An ignored test decodes one range at a time instead, and compares the same four fields with the entry:

```sh
docker compose run --rm -e FIGLENS_PROBE_FILE=<file.fig> dev cargo test --locked --lib node_index_ranges -- --ignored --nocapture
```

All 87,237 ranges of Material 3 pass, and each one starts where the one before it ends.

## Item limit against a file past it (2026-12-29)

[storytold/figcraft#4287](https://github.com/storytold/figcraft/issues/4287) links a public generated file: 8,000 copies of one screen, 3 MB, 120,288,033 items by the preflight's count (limit 16,777,216). Use it to check that a scoped decode still refuses safely. The smaller files below hold its first N screens, cut with a scratch script that is not in the repository.

Release builds on Linux aarch64 with 4 CPU: `main` at `65c83918` (binary SHA-256 `7e767e54…`) and, as "lazy", the proposed tree of #273 at `f5f1bf76` behind a scratch switch (`d4f66761…`).

| Case | Container, runs | Full decode | Lazy |
|---|---|---:|---:|
| All 8,000 screens, `tree` | 1 GB, one | refused, 0.18 s, 254 MiB | refused, 0.15 s, 258 MiB |
| 1,115 screens (16,765,173 items, 0.43 MB file), `nodes` of one screen | 4 GB, median of 3 | 947 ms, 2,567 MiB | 158 ms, 66 MiB |
| 1,100 screens, `nodes` of the whole page | 4 GB, median of 5 | 3,295 ms, 2,796 MiB | 3,966 ms, 2,843 MiB |
| 500 screens, `nodes` of the whole page | 4 GB, median of 5 | 1,514 ms, 1,275 MiB | 1,783 ms, 1,283 MiB |

- On 2026-12-29 the CLI `nodes` with the lazy tree on `b80593d` still refused all 8,000 screens in 1 GiB: 374 ms and 258 MiB, against 279 ms and 254 MiB for `main` (Linux x86_64, medians of three).
- The refusal is safe: in 1 GB the CLI exits 1 without output for each of eight commands, and the MCP server answers the next request.
- A file just under the limit is not: this one needed about 160 bytes for each item, so in 1 GiB the full decode of 1,115 screens was killed, the MCP server with it, or stalled. [Compact fields](performance.md#compact-kiwi-fields-2026-12-29-279) cut that to about 61 bytes and 981 MiB, which leaves little for the output; the table is from before. Do not raise the limit while a command decodes everything.
- When a command reads every node, a lazy tree saves no memory and was 18-20% slower here.
- Every layer is empty: one component without children or fills, and no blobs. The file says nothing about rendering.
