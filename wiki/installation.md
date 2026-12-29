# Installation acceptance

The public [first-success fixture](../examples/first-success/README.md) is original, MIT-licensed synthetic input. It is available in the source checkout, not the npm tarball. It establishes a repeatable parser/bundle path, not Figma editability, model quality or whole-design visual accuracy.

The three evidence layers (installer logic, candidate artifacts, published artifacts) are in [host acceptance](host-acceptance.md#three-separate-evidence-layers).

## Run candidate acceptance

Build into a new output directory, using targets matching the machines that will consume the artifacts. For local macOS arm64, for example:

```sh
mkdir -p dist/candidate-local-new
docker compose run --rm \
  -e FIGLENS_TARGETS=aarch64-apple-darwin \
  -e FIGLENS_DIST_DIR=dist/candidate-local-new \
  dist scripts/build-dist.sh
python3 -B scripts/pack-candidate.py dist/candidate-local-new
python3 -B scripts/check-installation.py \
  --artifacts dist/candidate-local-new --commit "$(git rev-parse HEAD)" --pi-version 1.4.0
```

Create the output directory on the host before Docker so the host-side npm packer can write beside the container-built archives on Linux. The directory must be run-owned; the packer refuses an existing candidate manifest. Default release scripts still write `dist/`. `prepare-npm.cjs [new-stage-directory]` can populate an isolated stage; omitting the argument keeps the existing `npm/` staging behavior. No global tools are installed.

The consumer check requires Python 3.9+ and the selected Node distribution with its adjacent npm CLI. It installs the real tarball offline into a fresh consumer with separate HOME, npm configuration/cache, native cache, Pi agent directory and temporary outputs. No repo node_modules, user credentials, global figlens or existing binary cache is used. An optional pinned Pi SDK is installed from npm into that consumer, with lifecycle scripts disabled; the loader/resource checks do not require those scripts or a paid model.

It verifies the exact package file allowlist, cold installation, warm reuse with no additional fetch, real concurrent first starts, and the cached native and model-runtime SHA-256. It then reuses `first-success-smoke.py` for version, frame and fully checked bundle contents. `mcp_smoke.py` is the importable stdio harness shared by installation, admission, GCS and baseline checks. It starts real native and installed-wrapper children (including a cold wrapper cache), sends initialize/initialized/tools-list/tool-calls over stdio, checks response IDs and content, rejects stdout logs and verifies recovery after an ordinary missing node. The same stdio harness checks numeric preflight/error codes and strict rejection/recovery. `check_index` runs the shipped binary's bundled SQLite with isolated XDG roots: a `--storage` prepare, status found again without it, reset, a new incarnation, the removed custom root recreated by an equivalent spelling (the ordinary path against the remembered `\\?\` form on Windows, a path through `..` elsewhere) and the source unchanged. `check_watch` runs two `watch run` holders on one shared runner: the first holder's PID alone is killed and the runner and second lease stay, a save is recorded and a saved search (`watch subscribe --query`) is evaluated after it with no `watch evaluate`, then the runner is lost (on Windows by terminating a test job object, with no breakaway, that the first holder ran in, so the runner must report `in_host_job`; elsewhere by killing its PID) and the second holder's renewal starts it again, and that holder's stdin EOF ends it. Holder lines are read with a 30 s timeout, never a tree kill; its temporary workspace is removed only after the runner is proven stopped, else kept and named on stderr. `check-opencode-holder.mjs` (`watch.opencodeHolder`) then drives the installed OpenCode adapter's CLI-path `start` in two sessions: the OS process list must show the cached native binary, not `bin/figlens.js`, as each holder; closing one session ends only its holder while the runner keeps running, and dispose releases the other; its temporary workspace goes once the runner stopped, and a failed run keeps it. `check-gcs-snapshot.py` adds isolated mock generation/refresh, changed-content, CLI/MCP diagnostic redaction and restricted-root checks; it never contacts GCS. CLI and MCP smoke commands share `installation.stop_process`: they own a POSIX session and kill its process group on failure or timeout; Windows uses `taskkill /T /F`. Output pipes are drained and the direct child is reaped. MCP requests have a 30-second response timeout by default, and stdin closes at shutdown; request failure or shutdown timeout also stops wrapper children. Only run-created temporary resources are removed.

`check-pi-integration.mjs` loads the installed extension through the installed Pi SDK's actual loader and runtime registry. It checks commands, tools, session-start MCP registration, public-frame reads through the adjacent wrapper, skill/workflow discovery and the stale-context note of a subscription it makes. The candidate check also connects to the exact registered MCP command, runs `check-pi-planning.mjs` against the installed entry, and runs `check-pi-preview.mjs` with the verified native binary override. The viewer lane uses real loopback sockets without the release-fetch preload, which intentionally rejects non-release URLs. It verifies readiness, failed replacement, close and shutdown. Scripted message sinks capture dispatch text; no model, interactive Pi session or browser reconstruction is claimed.

OpenCode/OMP profiles use explicit runtime/SDK paths and the same extracted candidate. Their native UI, permissions, MCP, mapping and ownership checks are documented in [host acceptance](host-acceptance.md). Their helper output directories are created fresh and removed with the consumer. No-model checks use isolated host configuration and no inherited provider credentials. The CI host job pins OpenCode 2.2.0 and its Linux archive hash, OMP 18.13.2 and Bun 1.4.3; CI uses the same candidate artifact as the existing CLI/Pi jobs. Added CI configuration is not evidence of a successful remote job.

## CI matrix and boundaries

`.github/workflows/test.yaml` retains existing Rust/Docker/Windows and viewer checks. `candidate-build` builds the Linux x64 musl, macOS arm64 and Windows x64 GNU archives on one runner each, in parallel, each with its own SHA256SUMS (the `Dockerfile.dist` image comes from the Actions layer cache; releases build theirs without it); `candidate` joins those sums, checks every archive against them and packs one npm tarball. All installation jobs download that same artifact set and compare its commit with their checkout; `host-watch` runs the OpenCode and OMP watch and stale lanes on Windows, `host-watch-macos` on macOS ([host acceptance](host-acceptance.md)). `library-fixture` builds the synthetic `mapping-fixture --library` output once in Docker for every installation job, so the native and wrapper library lanes run on each OS instead of skipping; it is a test input, not packaged. They set `TEMP`/`TMP` to `runner.temp`, so the isolated consumer directory lands on the runner's work drive: on Windows the default temp directory is on C:, where installing the Pi SDK took 108 s instead of 10 s. Job timeouts and read-only repository permissions apply; no release secrets or `pull_request_target` are involved.

| Runner | Node | Pi | Purpose |
|---|---|---|---|
| Ubuntu x64 | 18.0.0 | Not run: runtime unsupported | Exact CLI/npm engine floor |
| Ubuntu x64 | 22.19.0 | 1.3.0 | Exact Pi Node floor and minimum supported SDK |
| macOS 15 arm64 | 24 | 1.4.0 | Representative Node/SDK on macOS (`installation-macos`, not on pull requests) |
| Windows x64 | 24 | 1.4.0 | Real release-format extraction/startup and Pi loader |

The CLI package declares Node >=18; Pi 1.3.0 and 1.4.0 each declare >=22.19.0. The private workspace still declares >=22; clarify that to >=22.19.0 if it is intended to describe Pi SDK development. This batch does not raise either manifest's engines to avoid failures. macOS Intel, Linux arm64, Windows arm64 emulation, and the full OS × Node cross-product are not covered by this small installation matrix. See GitHub's [runner reference](https://docs.github.com/en/actions/reference/runners/github-hosted-runners) for the architecture of each label. CI runs are separate evidence: local successes do not establish a hosted job pass.

Run focused logic checks with `(cd npm && node --test)` and `python3 -B -m unittest discover -s scripts -p '*_test.py'`. Keep a local `listen EPERM` viewer restriction reported as blocked; do not relax security or rerun that operation elsewhere to manufacture a pass. The installation path uses stdio and test-only fetch injection, not an HTTP test server.
