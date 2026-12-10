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
import tempfile

EDIT_TOOLS = {"Edit", "Write", "MultiEdit", "NotebookEdit"}
MEMORY_WRITE_TOOLS = {
    "memory_ingest", "memory_supersede", "memory_upsert_entity", "memory_upsert_edge", "memory_invalidate",
    "memory_batch", "memory_add_module", "memory_add_feature", "memory_add_item", "memory_set_status",
    "memory_close_item", "memory_confirm", "memory_set_layout",
}

REASON = (
    "Before you finish: this session changed files and did not write a clean fact. "
    "You, this model, add a FACTS block at the end of the reply: a line FACTS: and then one line per fact: "
    "- decision | short-name | one sentence with the reason. Add module=<name> (and feature=<name>) "
    "after the short name to hang it under that module; add project=<id> when the work belongs to another project. "
    "Do not start another model. "
    "kind is decision, todo, bug, or test. Or call memory_add_item / memory_supersede / memory_set_status. "
    "Do not paste the whole reply into memory."
)

FACT_LINE = re.compile(r"^(decision|todo|bug|test)\s*\|\s*([^|]+?)\s*\|\s*(.+)$", re.IGNORECASE)
# Optional fields between the name and the sentence: module=payroll | feature=payable-days | project=rustgraph
FIELD = re.compile(r"^(module|feature|project)\s*=\s*(\S+)$", re.IGNORECASE)


def tool_uses(transcript_path):
    """Yield (tool name, edited file path or "") in order from a Claude Code JSONL transcript."""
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
                    tool_input = part.get("input") if isinstance(part.get("input"), dict) else {}
                    path = tool_input.get("file_path") or tool_input.get("notebook_path") or ""
                    yield str(part.get("name", "")), str(path)


def scratch_path(path):
    """A temp or scratchpad file: a throwaway, not a change to the project."""
    if not path:
        return False
    norm = path.replace("\\", "/").lower()
    temp = tempfile.gettempdir().replace("\\", "/").lower().rstrip("/")
    return ("/scratchpad/" in norm or norm.startswith(temp + "/") or norm.startswith("/tmp/")
            or "/appdata/local/temp/" in norm)


def last_assistant_text(transcript_path, limit=8000):
    """Everything this session's model wrote since the user's last message, line breaks kept.

    Claude Code stores each text block of one reply as its own transcript entry, so the
    reply is joined back together. Line breaks must survive: a FACTS block is found line
    by line. When the reply is long, its end is kept, because that is where FACTS sits.
    """
    blocks = []
    with open(transcript_path, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            if not isinstance(entry, dict):
                continue
            message = entry.get("message")
            content = message.get("content") if isinstance(message, dict) else None
            if isinstance(content, str):
                texts = [content]
            elif isinstance(content, list):
                texts = [part.get("text", "") for part in content if isinstance(part, dict) and part.get("type") == "text"]
            else:
                texts = []
            texts = [text.strip() for text in texts if text and text.strip()]
            if entry.get("type") == "user" and texts:
                blocks = []  # a new message from the user starts a new reply
            elif entry.get("type") == "assistant" and texts:
                blocks.extend(texts)
    text = "\n".join(blocks)
    return text if len(text) <= limit else text[-limit:]


FACTS_HEADER = re.compile(r"^[#>*_`\s]*facts\s*:?[*_`\s]*$", re.IGNORECASE)


def parse_facts(text):
    """Lines the same model wrote under a FACTS header. Empty when it wrote no clean fact.

    The header may be FACTS, FACTS:, **FACTS:** or ## FACTS, and the block may sit inside
    a code fence. Fact lines start with - or *.
    """
    rows = []
    started = False
    for line in text.splitlines():
        stripped = line.strip()
        if FACTS_HEADER.match(stripped):
            started = True
            rows = []  # the last FACTS block in the reply wins
            continue
        if not started:
            continue
        if stripped.startswith("```") or not stripped:
            continue
        if not stripped.startswith(("-", "*")):
            if rows:
                started = False
            continue
        match = FACT_LINE.match(stripped[1:].strip().strip("`"))
        if not match:
            continue
        fields = {}
        parts = [part.strip() for part in match.group(3).split("|")]
        while len(parts) > 1 and FIELD.match(parts[0]):
            key, value = FIELD.match(parts[0]).groups()
            fields[key.lower()] = value
            parts.pop(0)
        fact = " | ".join(parts).strip()
        if fact:
            rows.append((match.group(1).lower(), match.group(2).strip(), fact, fields))
    return rows


class VaultUnreachable(Exception):
    """The vault did not answer. Not the model's fault, so the stop is not blocked."""


def node_id(project, kind, value):
    """`payroll` -> `<project>.mod.payroll`; a full id (with a dot) is used as given."""
    return value if "." in value else f"{project}.{kind}.{value}"


def save_facts(transcript_path, folder):
    """Store FACTS lines with memory_add_item. Returns True when at least one was accepted.

    Raises VaultUnreachable when the server cannot be reached at all.
    """
    token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
    rows = parse_facts(last_assistant_text(transcript_path))
    if not token or not rows:
        return False
    import urllib.error
    import memory_context
    url = os.environ.get("RUSTGRAPH_URL", "http://127.0.0.1:8080")
    try:
        project, group = memory_context.resolve_project(url, token, folder or os.getcwd())
    except (urllib.error.URLError, OSError) as err:
        raise VaultUnreachable(str(err)) from err
    saved = 0
    for kind, name, fact, fields in rows:
        # project= sends the fact to another project's group: work on RustGraph done
        # from the HRMS folder belongs in the rustgraph group, not hrms.
        item_project = fields.get("project", project)
        item_group = item_project if "project" in fields else group
        arguments = {"project_id": item_project, "group_id": item_group, "kind": kind, "name": name, "fact": fact}
        if "feature" in fields:
            arguments["feature_id"] = node_id(item_project, "feat", fields["feature"])
        if "module" in fields:
            arguments["module_id"] = node_id(item_project, "mod", fields["module"])
        try:
            _, failed = memory_context.call(url, token, "memory_add_item", arguments)
        except (urllib.error.URLError, OSError) as err:
            raise VaultUnreachable(str(err)) from err
        except RuntimeError:
            failed = True
        if failed and ("module_id" in arguments or "feature_id" in arguments):
            # An unknown module or feature must not lose the fact: keep it on the project.
            arguments.pop("module_id", None)
            arguments.pop("feature_id", None)
            _, failed = memory_context.call(url, token, "memory_add_item", arguments)
        if not failed:
            saved += 1
    return saved > 0


def needs_reminder(uses):
    """True when a project file was edited after the last vault write.

    Edits to temp or scratchpad files do not count: they are not project changes.
    """
    last_edit = last_memory = -1
    for index, (name, path) in enumerate(uses):
        if name in EDIT_TOOLS:
            if not scratch_path(path):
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
        except VaultUnreachable:
            return  # the vault is down: nothing the model can do, so let the session stop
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
