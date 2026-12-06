# Claude Code

## First rule (strict): address and token live in the environment

The vault address comes from `RUSTGRAPH_URL` and the token from `RUSTGRAPH_TOKEN`. Never write either into this file or into `AGENTS.md`. If `RUSTGRAPH_TOKEN` is missing, ask the user for the token once. Do not invent one.

The same session model writes the vault. Do not start a second model.

@AGENTS.md
