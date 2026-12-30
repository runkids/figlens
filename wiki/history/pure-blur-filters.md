# Pure-blur filter intermediates (2026-10-26)

Compared main `d7275d6` (including #27) with raster-only removal of unused hard-alpha and single-input merge primitives. Docker Linux aarch64, Rust 1.97.1 release, resvg 0.48.1; actual CLI batch commands, five private files / fifteen frames, three fresh processes per configuration, alternating before/after, OS cache not flushed. One frame per command; walls include startup/decode. `--jobs 1` limits frames, not internal rendering; `RAYON_NUM_THREADS` is unset in both modes.

| Frame | `--jobs 1` before → after (ms) | Default before → after (ms) | Default VmHWM median before → after (MiB) |
|---|---:|---:|---:|
| small `20:2` | 906.1 → 823.9 (−9.1%) | 894.1 → 821.7 | 187.9 → 154.4 |
| medium `7:346` | 830.4 → 823.9 | 820.4 → 825.6 | 510.9 → 510.1 |

Earlier primitive profiling on `4ec0f36` attributes medium's cost mainly to GaussianBlur (586.16 ms across reference and two 2x composites), ColorMatrix (102.43) and Merge (93.18); its shadow graphs have no removable intermediates. Small's corresponding costs were 488.05 / 61.06 / 60.99 ms; removing unused intermediates saved 74.35 ms in the isolated SVG experiment. Tightening shadow regions changed pixels and was rejected. Small's 535 ms target was not reached; medium already meets 1450 ms on current main because #27 retains rendering parallelism, not because of this change. Medium default after VmHWM was 510.1 / 511.3 / 510.1 MiB; do not attribute its noisy memory to this optimization. Larger decoded-tree samples still exceed 510 MiB.

No other frame regressed over 10%. All 90 before/after archive pairs had identical entry names and bytes except the manifest, including SVG assets and PNG references/composites. This establishes preservation, not improved Figma accuracy. The earlier single-thread stage baseline is retained separately: `RAYON_NUM_THREADS=1` must not be described as current `--jobs 1`. Raw profiles and paired CLI observations remain in gitignored `samples/perf-2026-10-26/filter-work/`; no private fixtures are distributed.
