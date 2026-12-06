"""Cursor hooks for the same memory rules as Claude Code.

sessionStart loads the vault brief. afterFileEdit marks the chat dirty.
afterMCPExecution clears that mark when this model writes memory.
afterAgentResponse keeps the model's own last reply. stop writes FACTS lines
from that reply with memory_add_item, or asks this model once. No second model.
"""

import json
import os
import sys

import memory_reminder

STATE = os.path.join(os.path.expanduser("~"), ".rustgraph", "cursor")


def slot(conversation_id):
    folder = os.path.join(STATE, "".join(c for c in str(conversation_id or "default") if c.isalnum())[:80] or "default")
    os.makedirs(folder, exist_ok=True)
    return folder


def mark(folder, name):
    open(os.path.join(folder, name), "w", encoding="utf-8").close()


def has(folder, name):
    return os.path.exists(os.path.join(folder, name))


def main():
    event = json.load(sys.stdin)
    name = event.get("hook_event_name") or ""
    folder = slot(event.get("conversation_id"))
    if name == "sessionStart":
        import io
        from contextlib import redirect_stdout
        buf = io.StringIO()
        with redirect_stdout(buf):
            import memory_context
            memory_context.main()
        print(json.dumps({"additional_context": buf.getvalue()[:8000]}))
        return
    if name == "afterFileEdit":
        mark(folder, "edited")
        return
    if name == "afterMCPExecution":
        tool = str(event.get("tool_name") or event.get("mcp_tool_name") or "")
        short = tool.split("__")[-1]
        if short in memory_reminder.MEMORY_WRITE_TOOLS:
            mark(folder, "saved")
        return
    if name == "afterAgentResponse":
        text = event.get("text") or event.get("response") or ""
        with open(os.path.join(folder, "reply.txt"), "w", encoding="utf-8") as handle:
            handle.write(str(text))
        return
    if name == "stop":
        if event.get("status") != "completed" or not has(folder, "edited") or has(folder, "saved"):
            return
        if int(event.get("loop_count") or 0) > 0:
            return
        reply = ""
        path = os.path.join(folder, "reply.txt")
        if os.path.exists(path):
            reply = open(path, encoding="utf-8").read()
        rows = memory_reminder.parse_facts(reply)
        token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
        if token and rows:
            import memory_context
            url = os.environ.get("RUSTGRAPH_URL", "http://127.0.0.1:8080")
            root = (event.get("workspace_roots") or [os.getcwd()])[0]
            project, group = memory_context.resolve_project(url, token, root)
            saved = 0
            for kind, item_name, fact in rows:
                _, failed = memory_context.call(url, token, "memory_add_item", {
                    "project_id": project, "group_id": group, "kind": kind, "name": item_name, "fact": fact,
                })
                if not failed:
                    saved += 1
            if saved:
                mark(folder, "saved")
                return
        print(json.dumps({"followup_message": memory_reminder.REASON}))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        pass
    sys.exit(0)
