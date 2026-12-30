## gf2 Engineering Invariants

<!-- jit:invariants:begin -->
_No invariants declared._
<!-- jit:invariants:end -->

## JIT workflow

- `.jit/` is the checkout of the tracker repository; the code repository ignores it. A fresh clone mounts it with `scripts/tracker-bootstrap <path-or-url>`. On a host with a mounted tracker, its home is `git -C .jit remote get-url origin`; a fresh clone on that host mounts it with `scripts/tracker-bootstrap "$(git -C <primary-checkout>/.jit remote get-url origin)"`.
- Run jit from a linked worktree through `scripts/tracker-env jit ...`. The entry point sets `JIT_DATA_DIR` to the primary checkout's `.jit/`, where such a worktree finds the store's files, and `JIT_WORKTREE_ROOT` to the worktree. A gate run there records the caller's `JIT_AGENT_ID`, otherwise the holder of the issue's active lease, otherwise `agent:<worktree name>`. In the primary checkout jit records `JIT_AGENT_ID` when set, otherwise its configured agent; a change to an issue another agent leases is refused, naming the holder.
- jit limits each agent's indefinite leases by `[coordination] max_indefinite_leases_per_agent`, read from `.jit/config.toml`, which leaves it unset, so jit's default of two applies; `jit config show` prints the effective value. A lead holding more issues takes finite leases and extends each with `jit claim renew` before it expires; an indefinite lease needs a `jit claim heartbeat` within jit's claim stale threshold.
- Run skill scripts that require a local `.jit/` in the primary checkout. Read `.jit/reference/content-standards.md` before authoring issues or planning documents.
- Derive hierarchy, templates, gates, namespaces, and documentation paths from repository configuration.
- A label means what its `[namespaces.<ns>]` declaration in `.jit/config.toml` says it means; read that declaration before judging what a label on an issue claims.
- Use `jit issue status`, `jit query available`, and the dependency graph to select and sequence work.
- Save an issue's documents in the directory `jit doc dir <id>` prints, under `.jit/docs/`, and create every issue with a slug (`--slug`). `jit doc add` links only documents outside that directory; one that exists only on a branch is pinned to a branch commit (`--commit`) and re-linked unpinned when it lands.
- Rebase on `main` and follow the landing flow in `dev/index.md`. Code-producing issues use the `code-task` preset, including `landed`.
- Tracker changes are committed at will with `scripts/tracker-snapshot`. `scripts/tracker-snapshot --push` also pushes the store to its home; without `--push` it commits locally, and `git -C .jit push origin main` sends the commits. Before committing, the snapshot checks the store's references with `scripts/check-references.py --scope tracker` and refuses a fault in a file it would stage; `./scripts/cargo-ci.sh` and the hosted job check `--scope repository` only.
- Plan against the live graph. Create drafts with `jit issue batch-create --from-json <file> --after <planning-id>`. Pass `coverage-preview` and the automated `plan-review` before marking planning done.
- After verification and any required landing, run `jit issue update <id> --state done` to release eligible dependents. Gate evaluation leaves issue state unchanged. Review placeholders are advisory.
