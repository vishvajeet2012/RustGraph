"""Claude Code Stop hook: write the facts this session's model already stated.

If files changed after the last vault write, look for a FACTS block in the model's own
last reply and store each line with memory_add_item. No second model reads the chat.
If that block is missing, ask this same model once to write it. The second stop always
goes through. Any error lets the session stop.
"""

import json
import os
import re
import sys

EDIT_TOOLS = {"Edit", "Write", "MultiEdit", "NotebookEdit"}
MEMORY_WRITE_TOOLS = {
    "memory_ingest", "memory_supersede", "memory_upsert_entity", "memory_upsert_edge", "memory_invalidate",
    "memory_batch", "memory_add_module", "memory_add_feature", "memory_add_item", "memory_set_status",
    "memory_close_item", "memory_confirm",
}

REASON = (
    "Before you finish: this session changed files and did not write a clean fact. "
    "You, this model, add a FACTS block. Do not start another model. One line per fact: "
    "- decision | short-name | one sentence with the reason. "
    "kind is decision, todo, or bug. Or call memory_add_item / memory_supersede / memory_set_status. "
    "Do not paste the whole reply into memory."
)

FACT_LINE = re.compile(r"^(decision|todo|bug)\s*\|\s*([^|]+?)\s*\|\s*(.+)$", re.IGNORECASE)


def tool_uses(transcript_path):
    """Yield tool names in order from a Claude Code JSONL transcript."""
    with open(transcript_path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            message = entry.get("message") if isinstance(entry, dict) else None
            content = message.get("content") if isinstance(message, dict) else None
            if not isinstance(content, list):
                continue
            for part in content:
                if isinstance(part, dict) and part.get("type") == "tool_use":
                    yield str(part.get("name", ""))


def last_assistant_text(transcript_path, limit=4000):
    """The last thing this session's model wrote, not a new summary."""
    text = ""
    with open(transcript_path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            message = entry.get("message") if isinstance(entry, dict) else None
            content = message.get("content") if isinstance(message, dict) else None
            parts = []
            if isinstance(content, str):
                parts = [content]
            elif isinstance(content, list):
                parts = [part.get("text", "") for part in content if isinstance(part, dict) and part.get("type") == "text"]
            joined = "\n".join(part.strip() for part in parts if part and part.strip())
            if joined and entry.get("type") == "assistant":
                text = joined
    text = " ".join(text.split())
    return text if len(text) <= limit else text[: limit - 1] + "…"


def parse_facts(text):
    """Lines the same model wrote under FACTS:. Empty when it wrote no clean fact."""
    rows = []
    started = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.upper() == "FACTS:":
            started = True
            continue
        if not started or not stripped.startswith("-"):
            if started and rows and stripped:
                break
            continue
        match = FACT_LINE.match(stripped[1:].strip())
        if match:
            rows.append((match.group(1).lower(), match.group(2).strip(), match.group(3).strip()))
    return rows


def save_facts(transcript_path, folder):
    """Store FACTS lines with memory_add_item. Returns True when at least one was accepted."""
    token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
    rows = parse_facts(last_assistant_text(transcript_path, limit=8000))
    if not token or not rows:
        return False
    import memory_context
    url = os.environ.get("RUSTGRAPH_URL", "http://127.0.0.1:8080")
    project, group = memory_context.resolve_project(url, token, folder or os.getcwd())
    saved = 0
    for kind, name, fact in rows:
        _, failed = memory_context.call(url, token, "memory_add_item", {
            "project_id": project,
            "group_id": group,
            "kind": kind,
            "name": name,
            "fact": fact,
        })
        if not failed:
            saved += 1
    return saved > 0


def needs_reminder(names):
    last_edit = last_memory = -1
    for index, name in enumerate(names):
        if name in EDIT_TOOLS:
            last_edit = index
        elif name.startswith("mcp__rustgraph") and name.split("__")[-1] in MEMORY_WRITE_TOOLS:
            last_memory = index
    return last_edit > last_memory


def main():
    event = json.load(sys.stdin)
    if event.get("stop_hook_active"):
        return
    path = event.get("transcript_path")
    if not path:
        return
    if needs_reminder(list(tool_uses(path))):
        saved = False
        try:
            saved = save_facts(path, event.get("cwd"))
        except Exception:
            saved = False
        if saved:
            return
        print(json.dumps({"decision": "block", "reason": REASON}))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        pass  # never block on our own errors
    sys.exit(0)
