"""Install RustGraph memory for every project on this PC (Claude Code user scope).

  python scripts/install_user.py            # install or update
  python scripts/install_user.py uninstall  # remove

It registers one MCP server named "rustgraph" (scripts/rustgraph_local.py, which forwards
to the vault) and adds the SessionStart, Stop and PreToolUse (memory_scope.py) hooks to ~/.claude/settings.json, all with
absolute paths, so any folder opened in Claude Code gets its project's memory. A backup of
settings.json is written next to it before any change. The token stays in RUSTGRAPH_TOKEN.
"""

import json
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER_NAME = "rustgraph"
OLD_SERVER_NAMES = ("rustgraph-memory", "rustgraph-local")
MARKERS = ("memory_context.py", "memory_reminder.py", "memory_scope.py")
SETTINGS = os.path.join(os.path.expanduser("~"), ".claude", "settings.json")
CURSOR_HOOKS = os.path.join(os.path.expanduser("~"), ".cursor", "hooks.json")


def python_cmd(script, *args):
    quoted = " ".join([f'"{sys.executable}"', f'"{os.path.join(HERE, script)}"', *args])
    return quoted


def claude(*args):
    exe = shutil.which("claude")
    if not exe:
        return None
    return subprocess.run([exe, *args], capture_output=True, text=True, timeout=60)


def update_settings(install):
    settings = {}
    if os.path.exists(SETTINGS):
        with open(SETTINGS, encoding="utf-8") as handle:
            settings = json.load(handle)
        shutil.copy2(SETTINGS, SETTINGS + ".bak")
    hooks = settings.setdefault("hooks", {})
    for event in ("SessionStart", "Stop", "PreToolUse"):
        kept = []
        for group in hooks.get(event, []):
            group = dict(group)
            group["hooks"] = [h for h in group.get("hooks", []) if not any(m in str(h.get("command", "")) for m in MARKERS)]
            if group["hooks"]:
                kept.append(group)
        hooks[event] = kept
    if install:
        hooks["SessionStart"].append({"matcher": "startup|resume|clear|compact", "hooks": [
            {"type": "command", "command": python_cmd("memory_context.py"), "timeout": 20}]})
        hooks["Stop"].append({"hooks": [
            {"type": "command", "command": python_cmd("memory_reminder.py"), "timeout": 10}]})
        hooks["PreToolUse"].append({"matcher": "mcp__rustgraph.*", "hooks": [
            {"type": "command", "command": python_cmd("memory_scope.py"), "timeout": 10}]})
    for event in ("SessionStart", "Stop", "PreToolUse"):
        if not hooks[event]:
            del hooks[event]
    if not hooks:
        del settings["hooks"]
    os.makedirs(os.path.dirname(SETTINGS), exist_ok=True)
    with open(SETTINGS, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(settings, handle, indent=2)
        handle.write("\n")


def update_cursor(install):
    """User-level Cursor hooks, so every project gets the same stop check."""
    hooks = {"version": 1, "hooks": {}}
    if os.path.exists(CURSOR_HOOKS):
        with open(CURSOR_HOOKS, encoding="utf-8") as handle:
            hooks = json.load(handle)
        shutil.copy2(CURSOR_HOOKS, CURSOR_HOOKS + ".bak")
    command = python_cmd("cursor_memory.py")
    events = hooks.setdefault("hooks", {})
    for event in ("sessionStart", "afterFileEdit", "afterMCPExecution", "afterAgentResponse", "stop"):
        kept = [h for h in events.get(event, []) if "cursor_memory.py" not in str(h.get("command", ""))]
        if install:
            entry = {"command": command, "timeout": 20 if event in ("sessionStart", "stop") else 5}
            if event == "stop":
                entry["loop_limit"] = 1
            kept.append(entry)
        if kept:
            events[event] = kept
        else:
            events.pop(event, None)
    os.makedirs(os.path.dirname(CURSOR_HOOKS), exist_ok=True)
    with open(CURSOR_HOOKS, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(hooks, handle, indent=2)
        handle.write("\n")


def update_mcp(install):
    for name in (SERVER_NAME, *OLD_SERVER_NAMES):
        claude("mcp", "remove", "--scope", "user", name)
    if not install:
        return "removed"
    result = claude("mcp", "add", "--scope", "user", SERVER_NAME, "--",
                    sys.executable, os.path.join(HERE, "rustgraph_local.py"), "serve")
    if result is None:
        return "Claude Code CLI not found; add the MCP server by hand"
    if result.returncode != 0:
        return "could not add the MCP server: " + (result.stderr or result.stdout).strip()
    return "added"


def main():
    install = not (len(sys.argv) > 1 and sys.argv[1] == "uninstall")
    mcp = update_mcp(install)
    update_settings(install)
    update_cursor(install)
    if install:
        print(f"RustGraph memory installed for every project. MCP server: {mcp}. Hooks: {SETTINGS}")
        print("Restart VS Code and open a new Claude Code chat.")
    else:
        print(f"RustGraph memory removed. MCP server: {mcp}.")


if __name__ == "__main__":
    main()
