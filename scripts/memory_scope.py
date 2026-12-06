"""Claude Code PreToolUse hook: keep a session to its own project's memory.

An account's token can read and write every group it owns, so an AI working in one
project's folder could read or change another project's memory. This hook runs before each RustGraph memory
tool call:

- the call names this folder's group, or "default" (personal facts): it goes through;
- it names no group: this folder's group is filled in, so the server answers from here;
- it names another group: Claude Code asks the user first. Groups listed in
  RUSTGRAPH_ALLOW_GROUPS (comma separated) go through without asking.

The server does its part: a read by id that names a group refuses an item from another
group and says which group it is in, so the AI has to name that group, and then this
hook asks the user.

The folder's group comes from RUSTGRAPH_GROUP, else memory_resolve_folder on the server
(kept a day in a small cache file), else the folder name. Any error lets the call through:
this hook never stops work.
"""

import json
import os
import sys
import tempfile
import time

FREE_TOOLS = {"memory_list_groups", "memory_resolve_folder", "memory_link_folder"}
PERSONAL_GROUP = "default"
CACHE_SECONDS = 24 * 3600
CACHE_FILE = os.path.join(tempfile.gettempdir(), "rustgraph-scope.json")


def memory_tool(name):
    """memory_search for mcp__rustgraph__memory_search or mcp__rustgraph-memory__memory_search."""
    parts = name.split("__")
    if len(parts) < 3 or parts[0] != "mcp" or "rustgraph" not in parts[1]:
        return None
    return parts[-1]


def folder_group(folder):
    env = os.environ.get("RUSTGRAPH_GROUP", "").strip()
    if env:
        return env
    key = os.path.normcase(os.path.normpath(folder))
    try:
        with open(CACHE_FILE, encoding="utf-8") as handle:
            cache = json.load(handle)
    except (OSError, ValueError):
        cache = {}
    hit = cache.get(key) if isinstance(cache, dict) else None
    if isinstance(hit, dict) and time.time() - hit.get("at", 0) < CACHE_SECONDS and hit.get("group"):
        return hit["group"]
    group = None
    token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
    if token:
        try:
            sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
            import memory_context  # noqa: E402

            url = os.environ.get("RUSTGRAPH_URL", "http://127.0.0.1:8080")
            group = memory_context.resolve_project(url, token, folder)[1]
        except Exception:
            group = None
    group = group or os.path.basename(os.path.normpath(folder)).lower()
    if token:
        try:
            cache = cache if isinstance(cache, dict) else {}
            cache[key] = {"group": group, "at": time.time()}
            with open(CACHE_FILE, "w", encoding="utf-8") as handle:
                json.dump(cache, handle)
        except OSError:
            pass
    return group


def decide(event):
    """The hook's answer for one PreToolUse event, or None to let the call go on as it is."""
    if not isinstance(event, dict):
        return None
    name = memory_tool(str(event.get("tool_name", "")))
    if not name or name in FREE_TOOLS:
        return None
    args = event.get("tool_input")
    if not isinstance(args, dict):
        return None
    folder = os.environ.get("CLAUDE_PROJECT_DIR") or event.get("cwd") or os.getcwd()
    here = folder_group(folder)
    asked = str(args.get("group_id") or "").strip()
    if not asked:
        updated = dict(args)
        updated["group_id"] = here
        return {"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "permissionDecisionReason": f"RustGraph: this folder's memory group is {here}.",
            "updatedInput": updated,
        }}
    allowed = {item.strip() for item in os.environ.get("RUSTGRAPH_ALLOW_GROUPS", "").split(",") if item.strip()}
    if asked in (here, PERSONAL_GROUP) or asked in allowed:
        return None
    return {"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "ask",
        "permissionDecisionReason": (
            f"RustGraph: this session is for the memory group '{here}', but this call uses '{asked}'. "
            f"Allow it only if you asked for that project's memory."
        ),
    }}


def main():
    try:
        event = json.loads(sys.stdin.read() or "{}")
        answer = decide(event)
    except Exception:
        answer = None
    if answer:
        print(json.dumps(answer))


if __name__ == "__main__":
    main()
