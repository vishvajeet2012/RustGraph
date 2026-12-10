<p align="center">
  <img src="docs/logo.svg" alt="RustGraph" width="440">
</p>

# RustGraph

RustGraph is long-term memory for AI coding assistants. It keeps what the AI learns about your projects (modules, features, decisions, todos, bugs, and session notes) in a small graph database. Every fact carries dates, so you can ask what something looked like two months ago as well as what it looks like now.

## Resources

RustGraph is one small process.

| | Minimum |
|---|---|
| CPU | 1 core |
| RAM | 128 MB free for the process |
| Disk | 100 MB for the binary, the database, and a few backups |
| Network | the vault listens on localhost. A reverse proxy can publish HTTPS |

The database file grows with what you store. A backup is one extra copy of that file, and only the 7 newest copies are kept.

## Set up a PC (once)

1. Double-click `setup-memory.bat`, type your vault address and password, and press Enter. It checks the password with the server, saves it for this Windows user, and installs memory for every project on this PC (one MCP server named `rustgraph` and two hooks, in your Claude Code user settings; `scripts/install_user.py`, undo with `python scripts/install_user.py uninstall`).
2. Close every VS Code or Cursor window and open it again. In Claude Code, start a new chat. Cursor uses `.cursor/mcp.json` in this repo (approve `rustgraph` if asked).
3. Optional: [Ollama](https://ollama.com) with `ollama pull nomic-embed-text` adds vector similarity to meaning search. Not needed: without it, meaning search works through related words the AI adds itself.

To tie a folder to a project once (for example a checkout whose folder name differs from the project id), ask the AI: "link this folder to project my-app" (`memory_link_folder`). Sessions opened in that folder, or any folder inside it, then load that project's memory.

Need the password for a browser or another PC? Double-click `copy-memory-password.bat` on a PC that is already set up. It copies the password to the clipboard without showing it.

Python 3 must be installed (the hooks and the local helper are Python scripts with no extra packages).

## What happens on its own

| When | What | File |
|---|---|---|
| A Claude Code session starts, in any folder | The folder is matched to a project (linked folder, else the folder name) and a short brief of that project's memory (per-module open bugs, todos, and tests with an Unsorted fallback, the 8 newest decisions, every module with its features' status, and the last three sessions) is added to the AI's context. | `scripts/memory_context.py` |
| The AI is about to finish | If project files changed after its last memory update (ignoring temp/scratchpad edits), it is asked once to save what changed; skips blocking if the vault is unreachable. | `scripts/memory_reminder.py` |
| The AI saves or searches | The `rustgraph` MCP server on this PC forwards to the vault and fills in the project's group for new items. Meaning search sends the AI's related words (and vectors if Ollama runs). | `scripts/rustgraph_local.py` |

Hooks live in `~/.claude/settings.json` and the MCP server in Claude Code's user config, so they work in every project folder. Cursor uses `.cursor/hooks.json` in this repo and, after `python scripts/install_user.py`, the same hooks in `~/.cursor/hooks.json`. The stop hook stores only lines the model wrote under `FACTS:` (`decision | name | one sentence`, supporting `decision`, `todo`, `bug`, and `test`, plus optional `module=`, `feature=`, and `project=` fields). It does not save the whole reply and it does not call another model.

## Groups

Each project has its own group, named like the project folder (this one is `rustgraph`). Personal facts that are not about one project (people, machines, preferences) live in the `default` group. The server accepts any group name made of `a-z 0-9 . _ -`, so a new project needs no server change.

## How memory is organised

```
project ─has_module→ module ─has_feature→ feature ─status→ (current state, with dates)
project / module / feature ─todo→ task     ─bug→ bug     ─test→ test result
project ─decision→ decision
session notes are stored as episodes
```

Each project picks one layout, once, with `memory_set_layout`, so every session files things the same way:

- `tree` (recommended): project → module → feature → test/bug/decision/todo. Name the modules after the main parts, for example `["Frontend", "Backend"]`. Modules named there that do not exist yet are created. Parts in different modules are linked with plain edges such as `calls` or `depends_on`.
- `flat`: todos, bugs, decisions and tests hang straight on the project. Only for small or personal projects.

The layout is stored as a fact on the project (`uses_layout`), so changing it keeps the old one in history. `memory_project_context` and the SessionStart hook show it on top (`Layout: tree … Modules: Frontend, Backend`), or `Layout: not set` so the AI asks the user first. `memory_add_module`, `memory_add_feature` and `memory_add_item` still write, but return a warning when a write does not fit: a module that is not in the list, an item not hung on a module or feature in a tree project, or a module in a flat project.

When something changes, the old fact is ended, not deleted, and a new one starts (`memory_supersede`). That is how `memory_project_context` with `as_of` can show the past.

Every fact keeps two times: when it was true in the project (valid time: `valid_at`, `invalid_at`) and when the vault recorded or ended it (record time: `created_at`, `expired_at`). `as_of` asks "what was true on date X". `known_at` asks "what did the vault know on date X": facts recorded later are hidden, and a fact ended later still shows as open. Example: on Friday you record that the auth module changed last month. `as_of` set to last month shows the change, and `known_at` set to Thursday shows the old fact, because the vault did not know about the change yet. The full rules for the AI are in [AGENTS.md](AGENTS.md), rule 5.

## Graph page

`/ui` asks for the password once and remembers it in the browser (Log out forgets it). It shows a force-directed graph coloured by type, with a group picker, search, type filter (click the legend), focus on a node's neighbours (double-click), and a side panel with current facts and ended facts as history. With "Live" on it refreshes every 10 seconds and highlights what changed. The server sends at most 500 nodes per request; the page loads the pages one after another.

## MCP tools

| Tool | Use |
|---|---|
| `memory_project_context` | Start here: the project tree with current facts and edge ids; `as_of` for a past date, `known_at` for what the vault had recorded by a date. Without `group_id` it finds the project's group itself |
| `memory_set_layout` | Choose the project's layout once (`tree` recommended, or `flat`) and its modules; later sessions follow it |
| `memory_batch` | Many writes in one transaction: all or nothing |
| `memory_add_module`, `memory_add_feature`, `memory_add_item` | A module, a feature (with status), or a todo/bug/decision/test (optionally scoped to `module_id` or `feature_id`), each in one call |
| `memory_set_status`, `memory_close_item`, `memory_confirm` | New feature state (history kept), close a todo/bug with its outcome, mark facts as still true |
| `memory_suggest` | Rule-based proposals (entities, facts, todos, bugs, decisions, finished work) from a raw note; writes nothing |
| `memory_link_folder`, `memory_resolve_folder` | Tie a PC folder to a project, look it up |
| `memory_changes_since` | What was added, ended, or changed since a date |
| `memory_search` | Keyword and prefix search; `also` = related words for meaning search; `vector` + `model` for vector similarity; `include_ended` for history |
| `memory_get_entity`, `memory_timeline`, `memory_get_episode` | Read one item, its full history, or a session note. `memory_timeline` takes `valid_at` and `known_at` |
| `memory_upsert_entity`, `memory_upsert_edge`, `memory_ingest` | Save things, links, and session notes |
| `memory_supersede`, `memory_invalidate` | Replace a fact (keeps history) or end it |
| `memory_cleanup_report` | Duplicates, look-alikes, repeated or conflicting facts, closed-but-open items, todos/bugs/status not confirmed for 14 days, orphans |
| `memory_merge`, `memory_undo_merge` | Join two entities that are the same thing, or undo it |
| `memory_list_groups`, `memory_move_to_group` | See groups, move items into a project's group |
| `memory_embeddings_pending`, `memory_embeddings_upsert` | Used by the local helper to keep vectors current |
| `memory_export` | Every entity and edge id in a group |

Added on the PC: `memory_meaning_search` (related words, plus vectors when Ollama runs) and `memory_embed_sync` (optional, needs Ollama).

## Troubleshooting

| Problem | Fix |
|---|---|
| New tools do not show up in Claude Code | Start a new chat; an open chat keeps the tool list it started with |
| "RUSTGRAPH_TOKEN is not set" | Run `setup-memory.bat`, then restart VS Code |
| Wrong project's memory at session start | Ask the AI to link this folder to the right project (`memory_link_folder`) |
| The `rustgraph` server is missing | Run `python scripts/install_user.py`, then restart VS Code |
| Graph page asks for the password again | The saved one is wrong or was cleared; paste it with `copy-memory-password.bat` |

## Run locally

```bash
cargo run -p rustgraph -- serve --config config/default.toml --db rustgraph.sqlite
```

Then open `http://127.0.0.1:8080/ui`. `config/default.toml` ships with an empty token hash, so every authenticated call is refused until you set one.

## Auth

Store only the blake3 hash of the token:

```bash
printf '%s' "$TOKEN" | rustgraph hash-token
```

Put the digest in `auth.token_blake3_hex`. `auth.allowed_group_ids` lists the groups the token may use; `"*"` allows any well-formed group, and the first other entry is the default group. Production uses `["default", "*"]`. There is one token and no separate user accounts.

`/v1/health` and `/ui` need no token. Everything else needs `Authorization: Bearer <token>`.

Write tools also run a secret check that blocks plaintext secrets and passwords embedded in URLs (`scheme://user:password@host`), while allowing placeholders (`<password>`, `${DB_PASS}`) and an explicit `allow_secret: true` override when intentionally requested.

## HTTP routes

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/health` | `llm_enabled` (always false) and `mode` |
| GET | `/v1/metrics` | Prometheus text, including process memory |
| GET | `/ui` | Graph page |
| GET | `/v1/groups` | Groups this token can use, with counts |
| GET | `/v1/graph?group_id=&page=` | Nodes and edges, 500 nodes per page |
| POST | `/v1/entities`, `/v1/edges`, `/v1/episodes` | Save an entity, edge, or episode |
| GET | `/v1/search?q=&group_id=` | Keyword search over episodes |
| GET | `/v1/entities/{id}/timeline` | Facts of one entity, optionally `valid_at` |
| POST | `/v1/entities/{id}/merge`, `/v1/merges/{id}/undo` | Merge and undo |
| GET | `/v1/reviews?group_id=` | Facts flagged by the contradiction check |
| GET / POST | `/v1/export`, `/v1/import` | JSONL export and import of a group |
| DELETE | `/v1/groups/{id}` | Soft delete; needs header `X-Confirm-Delete: true` |
| POST | `/mcp` | MCP (JSON-RPC) with the tools above |

## Deploy & CI

GitHub Actions (`.github/workflows/ci.yml`) runs `cargo test --workspace`, `cargo clippy --workspace --all-targets`, and `python3 scripts/test_hooks.py` on every push and pull request, and uploads the `rustgraph-linux-x86_64` release binary from `main`.

If building manually, build on the PC, never on the server (AGENTS.md rule 2). The Linux binary is cross-compiled with zig:

```bash
python -m pip install ziglang && cargo install --locked cargo-zigbuild   # once
CARGO_ZIGBUILD_ZIG_PATH="<python site-packages>/ziglang/zig.exe" \
  cargo zigbuild --release --target x86_64-unknown-linux-musl -p rustgraph
```

On the server: start the new binary against a backup copy of the database on another port and check it; stop the service; copy `/var/lib/rustgraph/vault.sqlite*` to `/var/lib/rustgraph/backup-<time>/`; keep the old binary as `/opt/rustgraph/rustgraph.prev`; install the new one; start the service. SQLite keeps temp data in memory (`temp_store=MEMORY`) so `ProtectSystem=strict` systemd units do not fail on a read-only `/tmp`. Migrations run on start and must keep LF line endings (`.gitattributes`), because sqlx checks their bytes.

## Layout

| Path | What |
|---|---|
| `crates/graph-core` | Domain types and traits (no database or HTTP) |
| `crates/storage` | SQLite, repositories, project context, vectors, cleanup |
| `crates/api` | HTTP routes, MCP handler (`src/mcp.rs`), auth |
| `crates/rustgraph` | The binary: `serve` and `hash-token` |
| `dashboard/index.html` | The graph page, embedded in the binary |
| `migrations/` | Database schema (forward only) |
| `scripts/` | PC side: hooks and the local MCP helper |
| `docs/` | Logo files |

Do not commit `target/`, SQLite files, tokens, or a config with a real token hash.

## License

MIT. See [LICENSE](LICENSE).
