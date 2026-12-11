# sandman

```stele
kind: system
purpose: sandman — session ledger, memory cycle, recall and the launchd daemon (`serve`), plus `sandman-infer`, its local model server; docs/index.html is the design
commands:
  check: mise run check
  cover: mise run cover
  install: mise run install
  test: cargo test --workspace
invariants:
  - claim: every ledger, log and embedding-cache append is one O_APPEND write under a shared flock, opened again when forget replaced the file while it waited — no line lands in an unlinked file
    anchor: ※ locked-append
  - claim: the machine id is minted by a hard link from a temp file, so racing first runs agree on one id
    anchor: ※ machine-id
```

<!-- @stele -->

## Hazards (0 active)


## Map

| node | kind | purpose | unfold |
| ---- | ---- | ------- | ------ |

## Indexes

All invariants: `.stele/index/invariants.md` · all hazards: `.stele/index/hazards.md`

## Engine

`stele` CLI available → `stele root | unfold <id> | invariants --touching <path> | hazards | nodes --kind <k>`. MCP: `stele serve`.
No engine → everything above is complete; nested AGENTS.md files carry the detail (nearest file wins).
<!-- @end -->

## Map

| path                     | what                                                                                       |
| ------------------------ | ------------------------------------------------------------------------------------------ |
| `src/main.rs`            | the whole `sandman` binary: the root, the machine id, `mark`, `take`, `chart`, `check`, `defer`, `done`, `drop`, `due`, `forget`, `mcp`, `recall`, `remember`, `rethink`, `serve` and its tick (reconcile, embed, settle, encode, consolidate, reflect), `setup`, `show`, `status`, `upgrade` (hotswap's `manifest`), `version`; one file, recall's pipeline a closure in its arm (clippy's `single_call_fn` would fire on a module's entry), what recall and the tick share top-level |
| `src/utc.rs`             | RFC 3339 time, the one item both binaries share (`#[path]` in `infer/`) |
| `build.rs`               | both binaries' build identity (`infer/Cargo.toml`'s `build = "../build.rs"`): `SANDMAN_RELEASE`, the release workflow's `SANDMAN_VERSION` else the crate version; `SANDMAN_BUILD`, the short commit, `-dirty` over uncommitted work, `unknown` outside git |
| `src/prompts/<job>.md`   | a model job's default guidance (`encode`, `consolidate`, `reflect`, `judge`), `<job>.contract.md` its fixed contract; both embedded with `include_str!` |
| `tests/sandman.rs`       | end-to-end suite: the built binary over temp roots and Claude homes via `SANDMAN_ROOT`, `SANDMAN_MACHINE`, `CLAUDE_CONFIG_DIR`, a fixed local day via `SANDMAN_TODAY`, stub shell model commands via `SANDMAN_ENCODER`, `SANDMAN_CONSOLIDATOR` and `SANDMAN_REFLECTOR` (`exit 9` unless a test names one, and no review unless a test lowers `SANDMAN_REFLECT_MIN` from the harness's 1000); `launchctl` a stub a test plants on `PATH`, `HOME` a temp dir (so `~/Library/LaunchAgents` is one too); no `sandman-infer` child (`SANDMAN_INFER` empty) and nothing on `run/infer.sock` unless a test plants `stub`: a fake infer socket in a thread (embed and `pplx`) and a `curl` first on `PATH` (Jev; else one that refuses), each request logged to `<name>.in` by its op, a `<name>.fail` hook sourced first with the request in `$body`, embeddings `[clock, deploy, beta, 1]` from the text, decisions `<root>/answers` (`TYPESAFE_API_KEY` removed); `supervise` runs `serve` through a copy of the test binary as `sandman-next` behind a `sandman` link, its sibling child a planted stub; a `Daemon` guard kills every `serve` it starts (SIGTERM one whose coverage counts: a SIGKILL writes no profile) |
| `docs/index.html`        | the page, linking the recall, knowledge and intentions pages: data root, `mark`, `take`, `chart`, `forget`, `serve` (with `setup`, `status`, `version`), `encode`, `consolidate`, `reflect`, the memory cycle, next; two d3 charts, the daemon's lifecycle, forget's order and the cycle's four figures |
| `docs/knowledge.html`    | the knowledge store's design page: the problem, the three memory systems and what maps to what, the store, how a page is written and revised (the split figure), the playbook's shape, recall, next, open questions |
| `docs/intentions.html`   | prospective memory's design page: the problem, time- and event-based, the verbs, the store, what the seed shows (the timeline figure, the pinned due block), surfaced never acted on, next, open questions |
| `docs/recall.html`       | `recall`'s design page: the problem, the flow (the seed and the agent's pull), one section per decision, the agent's tools (commands and MCP), the pane; the reach chart and the flow figure; what is not built marked next |
| `docs/charts/*.js`       | one ES module per chart over `lib.js`'s chrome and `chart.css`, both pages' chart styles; d3 7.9.0 is the page's global |
| `docs/data/chart.json`   | the timeline's sample: `tests/sandman.rs` `chart` fails unless it is the verb's output     |
| `docs/data/recall-reach.json` | the reach chart's counts per bank, banks unnamed, from `sandman-next chart` (2026-11-13) |
| `docs/data/recall-*.txt` | the recall page's samples: `tests/sandman.rs` `recall` fails unless `-seed` is the seed's stdout and `-digest` a pull's |
| `docs/data/flow.json`    | the data-flow chart's moments, nodes and edges, ①–④ marking the order a session passes them; `next` nodes are not built yet |
| `Cargo.toml`             | the workspace (`sandman`, `infer/`): its shared package fields and the rust base's `lints.toml` verbatim as `[workspace.lints.*]`, both members `[lints] workspace = true`; the one opt-out and `signal-hook` carry their reasons |
| `infer/src/main.rs`      | `sandman-infer`, one file: the socket, the accept loop, the worker that loads both models and runs `embed` and `decide`, a GGUF metadata reader (llama.cpp's model keeps no array) |
| `infer/Cargo.toml`       | `llama-cpp-2` pinned `=0.1.161`, no default features, `metal` on macOS only (Linux builds for the CPU); `multiple_crate_versions` opted out in the source, llama-cpp-2's own tree |
| `infer/tests/infer.rs`   | its end-to-end suite: the built binary over temp roots and the tiny models, stdin a pipe its guard holds (as `serve` does), one daemon booting at a time under a lock in the temp dir (daemons booting at once race for Metal's shader cache on disk, and one dies of SIGBUS); `parity` holds it to the real ones when `SANDMAN_INFER_PARITY` is set, else returns at once |
| `infer/tests/fixture.py` | writes `decider.gguf` and `embed.gguf` (49 KB each): a seeded one-layer llama over a byte-level vocab, the first with the `pplx_decider.*` keys; regenerate with `uv run --no-project --with gguf==0.19.0 --with numpy==2.5.5 python -I infer/tests/fixture.py infer/tests` |
| `infer/tests/golden.py`  | writes `golden.json`: requests rendered and tokenised by the official encoder (`text`, `ids`, `markers`), and `syn-a`'s and `syn-b`'s native nouls; the owner's machine only (`~/.sandman/eval/recall/local/.venv/bin/python -I infer/tests/golden.py infer/tests/golden.json`) |

The gate is `mise run check` over the workspace (fmt, clippy `-D warnings`, `cover` at 100 % of lines; `cmake` pinned for llama.cpp's build), run by hk's pre-push (`hk install --mise` once per clone) and by CI. `lints check` from jgeschwendt/rust holds `Cargo.toml` to the base. Tests never touch `~/.sandman` or a real server; a child keeps the parent env (llvm-cov's `LLVM_PROFILE_FILE`), with `HOME`, `CLAUDE_*`, `PATH`, `SANDMAN_*` and `TYPESAFE_API_KEY` replaced.

## Contracts

The pages are the contract, byte for byte: stdin and stdout shapes, ledger lines, file layouts, exit codes, error text, env vars and their defaults. Cite a section as `docs/<page>.html#<id>`; never restate one here. A change to a verb changes its section in the same commit.

| verb or job | section |
| ----------- | ------- |
| `chart` | `docs/index.html#chart` |
| `check` | `docs/index.html#cycle-check` |
| consolidate, the order measure | `docs/index.html#consolidate`, `docs/index.html#cycle-rewrite` |
| `defer`, `done`, `drop`, `due` | `docs/intentions.html#verbs`, `docs/intentions.html#store` |
| encode, the model run, the token file | `docs/index.html#encode` |
| `forget` | `docs/index.html#forget` |
| graduation | `docs/index.html#cycle-graduate` |
| `mark`, the locked append | `docs/index.html#mark` |
| `mcp` | `docs/recall.html#mcp` |
| the note, the rewrite line | `docs/index.html#cycle-note`, `docs/index.html#cycle-rewrite` |
| `recall` | `docs/recall.html#pass`, each stage in the section it links |
| reflect | `docs/index.html#reflect` |
| release, the sweep | `docs/index.html#cycle-release` |
| `remember` | `docs/recall.html#remember` |
| `rethink` | `docs/index.html#cycle-rethink` |
| the root, the machine id, usage | `docs/index.html#root` |
| `sandman-infer` | `docs/recall.html#infer`, `docs/recall.html#parity` |
| `serve`, `setup`, `status`, `upgrade`, `version` | `docs/index.html#serve` |
| `--session`, `<me>` | `docs/recall.html#tool` |
| `show` | `docs/recall.html#show` |
| strength, decay | `docs/index.html#cycle-strength` |
| `take` | `docs/index.html#take` |

## Operations

- `mise run install`: a dev build to `~/.local/bin/sandman-next` and its child `sandman-infer-next`, beside the release; `sandman setup` never wires it.
- `sandman setup` installs the release and loads or swaps the daemon; `sandman status` is its health; `sandman upgrade --check` is what the next swap would run.
- `SANDMAN_INFER_PARITY=<decider.gguf>:<embedding.gguf>:<dir of syn.jsonl and syn.ollama.jsonl> cargo test --release -p sandman-infer --test infer parity -- --nocapture` runs the parity test and prints what it measured; unset, it passes at once (CI).
- The owner's steps: registering the MCP server, `claude mcp add --scope user sandman -- ~/.local/bin/sandman mcp`; and, once a year (the token's life), `claude setup-token` in a terminal, then `install -m 600 /dev/stdin ~/Codes/claude-oauth-token`, paste, Ctrl-D.
