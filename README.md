# memory-mcp

Persistent storage for the v2 self-learning prompt, exposed as an MCP server. Plugs into MCP hosts (Claude Desktop, Claude Code, custom clients) over stdio.

Two backends ship today:

| Backend  | Best for                                   | Cost        |
|----------|--------------------------------------------|-------------|
| `dynamo` | Multi-device sync, production              | AWS charges |
| `duckdb` | Local single-machine use, dev, free-tier   | $0          |

Pick one with `MEMORY_BACKEND=dynamo` (default) or `MEMORY_BACKEND=duckdb`. Both expose the same MCP tools and wire format — switching is a config change, not a code change.

## Tools

| Tool                  | Purpose                                              |
|-----------------------|------------------------------------------------------|
| `memory_recall`       | Get the slice for the current turn (pin + path + tag)|
| `memory_show`         | Verbatim listing for a path/tag                      |
| `memory_add`          | `+M{id}` — new entry                                 |
| `memory_supersede`    | `>M{old}→M{new}` — replace, lineage preserved        |
| `memory_update`       | `~M{id}` — single-field update                       |
| `memory_delete`       | `×M{id}` — forget                                    |
| `memory_link`         | `↔M{a}—M{b}` — bidirectional, untyped link           |
| `memory_link_typed`   | `M{a}→[kind]→M{b}` — directional, typed link         |
| `memory_add_task`     | Capture a task (stakeholder, deadlines, blocks, …)   |
| `memory_update_task`  | Replace the task block on an existing task entry     |
| `memory_index`        | Auto-generated TOC for the prompt header             |

## Build

```bash
cargo build --release          # binary at target/release/memory-mcp
```

The DuckDB backend uses the `bundled` feature, so no system `libduckdb` is needed.

## Backends

### DuckDB (local, free)

A single embedded file. No service to run, no credentials, no per-request cost.

```bash
export MEMORY_BACKEND=duckdb
export MEMORY_USER_ID=you@example.com
# Optional. Defaults to ~/.local/share/memory-mcp/memory.duckdb
export MEMORY_DUCKDB_PATH=/path/to/memory.duckdb

./target/release/memory-mcp
```

Schema is created automatically on first run. The file is a regular DuckDB database — open it with the `duckdb` CLI any time you want to inspect or back up.

| Var                  | Required | Notes                                                 |
|----------------------|----------|-------------------------------------------------------|
| `MEMORY_BACKEND`     | yes      | `duckdb`                                              |
| `MEMORY_USER_ID`     | yes      | Logical owner — the same value scopes all your data   |
| `MEMORY_DUCKDB_PATH` | optional | Default `~/.local/share/memory-mcp/memory.duckdb`     |
| `RUST_LOG`           | optional | `info`, `debug`, etc. Logs go to stderr               |

### DynamoDB (production)

Single table, partitioned by `user_id`:

| Key   | Type | Notes                                    |
|-------|------|------------------------------------------|
| PK    | `user_id` (S) | Memory owner (email, UUID, etc.)         |
| SK    | `entry_id` (S) | `M001`, `M002`, … (or `__counter__`)    |

Attributes: `entry_type`, `path`, `tags` (SS), `date_ym`, `content`, `pinned` (BOOL), `supersedes`, `linked_to` (SS), `created_at`, `updated_at`.

GSI `path-index`: `user_id` (HASH) + `path` (RANGE) — enables `begins_with` queries for path-prefix recall.

ID allocation uses an atomic counter row (`entry_id = __counter__`) updated via `UpdateItem ADD`.

```bash
# 1. Create the table.
export AWS_REGION=us-west-2
export MEMORY_TABLE_NAME=memory_entries
./scripts/create_table.sh

# 2. Run.
export MEMORY_BACKEND=dynamo            # or omit — dynamo is the default
export MEMORY_USER_ID=you@example.com
./target/release/memory-mcp
```

| Var                      | Required | Notes                                  |
|--------------------------|----------|----------------------------------------|
| `MEMORY_BACKEND`         | optional | Default `dynamo`                       |
| `AWS_ACCESS_KEY_ID`      | yes\*    | Or any credential source the AWS SDK supports (profile, IMDS, SSO, etc.) |
| `AWS_SECRET_ACCESS_KEY`  | yes\*    |                                        |
| `AWS_REGION`             | yes      | e.g. `us-west-2`                       |
| `AWS_SESSION_TOKEN`      | optional | For STS / assumed roles                |
| `MEMORY_TABLE_NAME`      | optional | Defaults to `memory_entries`           |
| `MEMORY_USER_ID`         | yes      | Partition key — identifies the owner   |
| `RUST_LOG`               | optional | `info`, `debug`, etc. Logs go to stderr|

\* The SDK's default credential chain is used, so any standard AWS auth method works.

## Claude Desktop config

DuckDB:

```json
{
  "mcpServers": {
    "memory": {
      "command": "/path/to/memory-mcp/target/release/memory-mcp",
      "env": {
        "MEMORY_BACKEND":     "duckdb",
        "MEMORY_USER_ID":     "you@example.com",
        "MEMORY_DUCKDB_PATH": "/Users/you/Library/Application Support/memory-mcp/memory.duckdb"
      }
    }
  }
}
```

DynamoDB:

```json
{
  "mcpServers": {
    "memory": {
      "command": "/path/to/memory-mcp/target/release/memory-mcp",
      "env": {
        "MEMORY_BACKEND":        "dynamo",
        "AWS_ACCESS_KEY_ID":     "AKIA…",
        "AWS_SECRET_ACCESS_KEY": "…",
        "AWS_REGION":            "us-west-2",
        "MEMORY_TABLE_NAME":     "memory_entries",
        "MEMORY_USER_ID":        "you@example.com"
      }
    }
  }
}
```

## Usage from a model

The v2 prompt protocol maps cleanly:

- Session start → call `memory_recall` with no args (returns pinned only) and `memory_index` to populate the TOC.
- Each turn → call `memory_recall(path_prefix=…, tag=…)` before composing the answer.
- On a learning → call the matching delta tool (`memory_add`, `memory_supersede`, etc.) inline.
- `show memory` → `memory_show`.
- `forget M{id}` → `memory_delete`.

The tools return wire-format lines (`M042 / pin·fix / work.cpp.tmpl / @odr / 2026-04 / …`) so the model can drop the result straight into its `[recall: …]` trace.

### Task capture flow

Tasks live in the same table as notes — `kind = task` plus a `task` block on the entry. When the user mentions something they need to do, the model calls `memory_add_task` with at least `path`, `content`, `title`, and `stakeholder`; richer signals (`hard_deadline`, `external_waiter`, `goal_link`, `reversibility`, `blocks`, `blocked_by`) sharpen the placement.

The tool returns the persisted entry plus a computed `quadrant` (`do` / `schedule` / `delegate` / `delete`) following Eisenhower:

- **Urgent** if `hard_deadline` ≤ 3 days, `external_waiter` is set, or `blocks` is non-empty.
- **Important** if `goal_link` is set, `stakeholder` weight ≥ 0.5 (Customer / Manager / Spouse / Team / Other), or `reversibility = irreversible`.

To progress a task (status change, mark `done_at`, attach `next_action`), do a read-modify-write: `memory_recall` → mutate the `task` block locally → `memory_update_task` with the full new block. For dependencies, `memory_link_typed` with `kind=blocks` records the directed edge.

## Architecture

The persistence layer is abstracted behind a `MemoryBackend` trait (`src/backend/mod.rs`). Both backends implement the same trait and share the post-processing logic for `recall` and the TOC formatter.

```
src/
├── main.rs            # Selects backend from MEMORY_BACKEND, wires the server.
├── server.rs          # MCP tool definitions; holds Arc<dyn MemoryBackend>.
├── types.rs           # Entry, EntryType, EntryStatus — backend-agnostic.
└── backend/
    ├── mod.rs         # MemoryBackend trait + shared helpers.
    ├── dynamo.rs      # AWS DynamoDB impl.
    └── duckdb.rs      # Local DuckDB file impl.
```

Adding a new backend is implementing the trait and adding a branch in `main.rs`.

## Scaling notes

### DynamoDB

- Tag queries use a `FilterExpression`, which scans within the user partition. Fine for hundreds of entries; for tens of thousands per user, add an inverted-index table keyed `user_id#tag` → `entry_id`.
- The atomic counter is a single row and serializes ID allocation per user. That's the intended semantics (monotonic IDs); throughput per user is bounded by DDB's per-item write rate (~1 KB/s sustained, much higher burst).
- `list_all` paginates via `LastEvaluatedKey` so it handles arbitrarily large memories, but `build_index` loads everything into memory — keep the per-user cap (~80 entries from the prompt protocol) and you'll be fine.

### DuckDB

- Single-process: the database file is locked while `memory-mcp` is running, so don't point two MCP servers at the same file.
- Tag matching uses `LIKE '%"tag"%"'` against the JSON-encoded tag list. At prompt-scale (hundreds of entries) this is well under a millisecond; at hundreds of thousands you'd want a normalized tags table.
- The DuckDB file is portable — copy it to back up, sync via Dropbox/iCloud if you want cross-machine memory without paying for AWS.
