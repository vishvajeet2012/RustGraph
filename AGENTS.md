# Agent rules for RustGraph

These rules apply to every AI agent working in this repository (Claude Code, Cursor, Codex, and others).

## First rule (strict): address and token live in the environment

The vault address is read from `RUSTGRAPH_URL` (default `http://127.0.0.1:8080`); the MCP endpoint is that address plus `/mcp`.

- Do not write the vault token, a token hash, or a password into `AGENTS.md`, `CLAUDE.md`, or any other file in the repo.
- The token lives only in the user environment `RUSTGRAPH_TOKEN`, or in the password the user types into `/ui`.
- If `RUSTGRAPH_TOKEN` is missing, ask the user for the token once. Do not invent one, do not search the repo for one, and do not paste it into a markdown file.
- One model only: the AI already in this session writes the vault. Do not start Ollama or any other model.

## Rule 1 (strict): the server never calls an AI

The RustGraph server is a memory vault only. It stores and returns data. It never calls an LLM, an embedding API, or any other AI service.

- `llm.enabled` stays `false` in every config, including production on the VPS. Do not add a config, flag, or env var that turns it on.
- Do not add an HTTP client (`reqwest` or any other) to the server's request path, jobs, or startup.
- Do not implement a transport for the `llm` crate's `LlmProvider`. Leave the crate as it is. Do not wire it into `ingestion`, `resolver`, `jobs`, or `api`.
- Do not add embedding generation on the server. If vectors are ever stored, the client computes them and sends them.
- Do not put AI credentials on the VPS: no `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, OAuth login, or Claude Code install.
- Episodes are stored with `extraction_status = 'skipped'`. The server does not extract entities or edges from text.
- All thinking happens on the client. The AI agent on the developer PC reads the text, decides the entities, edges, and facts, and writes them with `memory_upsert_entity`, `memory_upsert_edge`, and `memory_ingest`.
- Server-side logic must be deterministic: exact-name and alias matching, rule-based contradiction checks, FTS5 keyword search, and bounded graph traversal.

A change that breaks this rule must not be merged. If a task seems to need an AI call on the server, stop and ask the user.

## Rule 2: development happens on the PC

Build, test, and run clippy on the local PC. Do not compile Rust on the VPS. The VPS runs only the release binary.

## Rule 3: testing

Do not mark a feature done until you have built it and run the change.

## Rule 4: no secrets in the repo or in the vault

Do not commit tokens, token hashes, `.pem` keys, or SQLite files. Do not store passwords or tokens as facts in the memory vault.

## Rule 5: AI memory lives in the vault, not in local files

The user's AI memory is stored only on the RustGraph server, reached through the MCP server `rustgraph` (user scope, `scripts/rustgraph_local.py`). Do not write project memory to local memory files.

Groups: every project has its own group named like the project id. This project's group is `rustgraph`; pass `group_id: "rustgraph"` on every memory call. Personal facts (people, machines, preferences) live in group `default`. The server accepts any well-formed group (`allowed_group_ids` contains `"*"`).

Search: use `memory_meaning_search` and pass `also` with related words you think of (synonyms, other names, Hindi/English). That is the meaning search. Do not start a second model to embed or extract. The server never runs a model, so Rule 1 still holds.

Writes: prefer one `memory_batch` (all or nothing) or the one-call helpers `memory_add_module`, `memory_add_feature`, `memory_add_item`, `memory_set_status`, `memory_close_item`. For a raw note, `memory_suggest` proposes what to write; check each suggestion before writing it. When you check a fact and it is still true, `memory_confirm` it.

Housekeeping: run `memory_cleanup_report` (with `model: "nomic-embed-text"`) now and then, and fix what it lists with `memory_merge`, `memory_supersede`, or `memory_invalidate`.

At session start, the SessionStart hook (`scripts/memory_context.py`) loads the project's memory and starts embedding new items in the background. If it did not load, call `memory_project_context` with `project_id = rustgraph` and `group_id = rustgraph`.

Layout:

| Thing | Entity | Edge |
|---|---|---|
| Project | `entity_type=project`, id `rustgraph` | — |
| Module | `entity_type=module`, id `mod-<name>` | `has_module` from the project |
| Feature | `entity_type=feature`, id `feat-<name>` | `has_feature` from its module |
| Feature state | — | `status` from the feature to its module, state in `fact` |
| Decision, todo, bug, preference | `entity_type=decision` / `task` / `bug` / `preference` | `decision` / `todo` / `bug` / `prefers` from the project or person |
| Session log | episode, `source_type=session` | — |

Layout choice: the top of `memory_project_context` says which layout the project follows. If it says `Layout: not set`, show the user the options of `memory_set_layout` (recommend `tree`, with the project's main parts as modules) and call it once. After that follow the layout shown, and fix any write that returns a layout warning.

New projects use ids prefixed with the project id (`<project>.mod.<name>`, `<project>.feat.<name>`) so they do not collide.

After finishing a task, before the final reply:

1. For each feature whose state changed, call `memory_set_status` (it supersedes the current `status` edge). Never edit an old fact; history is how "what was it two months ago" is answered.
2. Add new modules and features with `memory_add_module` and `memory_add_feature`.
3. Record decisions the user made, with the reason.
4. When a todo or bug is finished, call `memory_close_item` with the outcome. Open items stay in the session-start context; closed ones stay in history.
5. Ingest one short session episode: what was done, what changed, and what is left. If you do not call the tools, end the reply with a FACTS block, one clean fact per line, not the whole reply:

```
FACTS:
- decision | short-name | one sentence with the reason
- bug | short-name | module=payroll | one sentence (hangs it under that module)
- todo | short-name | project=rustgraph | one sentence (work for another project)
```

   kind is decision, todo, bug, or test. `module=` / `feature=` take a short name (`payroll`) or a full id. Write facts worth keeping, not every check you ran.

`kind` is `decision`, `todo`, or `bug`. The stop hook stores those lines. It does not call another model.

Store facts, not chat. Write each fact as one sentence that is still true and useful when read months later.
