"""RustGraph on the PC: one MCP server for every project, plus optional embeddings.

`serve` is a stdio MCP server named "rustgraph". It forwards every vault tool to the
server and adds two things on the PC:
  - the project's group is filled in from the folder Claude Code was opened in
    (memory_link_folder maps folders to projects; otherwise the folder name is used);
  - memory_meaning_search: related-word search, plus vector search when Ollama runs.
The vault server never runs an AI model. Ollama is optional.

  python scripts/rustgraph_local.py serve           # stdio MCP server
  python scripts/rustgraph_local.py sync [group...] # embed pending items (needs Ollama)
  python scripts/rustgraph_local.py project         # print the project for this folder

Environment:
  RUSTGRAPH_TOKEN        bearer token (required)
  RUSTGRAPH_URL          default http://127.0.0.1:8080
  RUSTGRAPH_GROUP        default group; default is the project folder name, lowercased
  RUSTGRAPH_EMBED_MODEL  Ollama embedding model, default nomic-embed-text
  OLLAMA_URL             default http://127.0.0.1:11434
"""

import json
import os
import sys
import time
import urllib.error
import urllib.request

SERVER = os.environ.get("RUSTGRAPH_URL", "http://127.0.0.1:8080").rstrip("/")
OLLAMA = os.environ.get("OLLAMA_URL", "http://127.0.0.1:11434").rstrip("/")
MODEL = os.environ.get("RUSTGRAPH_EMBED_MODEL", "nomic-embed-text")
BATCH = 32
PROTOCOL_VERSIONS = ["2025-06-18", "2025-03-26", "2024-11-05"]

# nomic-embed-text is trained with these task prefixes; other models ignore them harmlessly.
DOC_PREFIX = "search_document: " if MODEL.startswith("nomic-embed") else ""
QUERY_PREFIX = "search_query: " if MODEL.startswith("nomic-embed") else ""


def project_folder():
    return os.environ.get("CLAUDE_PROJECT_DIR") or os.getcwd()


_PROJECT = None


def current_project():
    """(project_id, group_id) for this folder: a linked folder on the server, else the folder name."""
    global _PROJECT
    if _PROJECT is None:
        folder = project_folder()
        fallback = os.path.basename(os.path.normpath(folder)).lower()
        project, group = os.environ.get("RUSTGRAPH_PROJECT"), os.environ.get("RUSTGRAPH_GROUP")
        if not project or not group:
            try:
                found, failed = remote("memory_resolve_folder", {"folder": folder})
                if not failed and isinstance(found, dict) and found.get("found"):
                    project = project or found["project_id"]
                    group = group or found["group_id"]
            except Exception:
                pass
        _PROJECT = (project or fallback, group or project or fallback)
    return _PROJECT


def default_group():
    return current_project()[1]


def post(url, payload, headers=None, timeout=60):
    request = urllib.request.Request(url, json.dumps(payload).encode(),
                                     {"Content-Type": "application/json", **(headers or {})})
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return json.loads(response.read())


def remote(tool, arguments):
    """Call a vault tool. Returns (structured_or_text, is_error)."""
    token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
    if not token:
        raise RuntimeError("RUSTGRAPH_TOKEN is not set")
    reply = post(f"{SERVER}/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                   "params": {"name": tool, "arguments": arguments}},
                 {"Authorization": "Bearer " + token})
    if "error" in reply:
        raise RuntimeError(reply["error"].get("message", "server error"))
    result = reply.get("result", {})
    text = "".join(part.get("text", "") for part in result.get("content", []))
    return result.get("structuredContent", text), bool(result.get("isError"))


def embed(texts, prefix):
    reply = post(f"{OLLAMA}/api/embed", {"model": MODEL, "input": [prefix + t for t in texts]}, timeout=120)
    vectors = reply.get("embeddings")
    if not vectors or len(vectors) != len(texts):
        raise RuntimeError("Ollama returned no embeddings")
    return vectors


def ollama_ready():
    try:
        with urllib.request.urlopen(f"{OLLAMA}/api/version", timeout=3):
            return True
    except Exception:
        return False


def sync(group, budget_seconds=120.0):
    """Embed pending items of one group until done or out of time. Returns (stored, left)."""
    started, stored = time.monotonic(), 0
    while time.monotonic() - started < budget_seconds:
        pending, failed = remote("memory_embeddings_pending", {"group_id": group, "model": MODEL, "limit": BATCH})
        if failed:
            raise RuntimeError(str(pending))
        items = pending.get("items", [])
        if not items:
            return stored, 0
        vectors = embed([item["text"] for item in items], DOC_PREFIX)
        payload = [{"kind": item["kind"], "id": item["id"], "text_hash": item["text_hash"], "vector": vector}
                   for item, vector in zip(items, vectors)]
        result, failed = remote("memory_embeddings_upsert", {"group_id": group, "model": MODEL, "items": payload})
        if failed:
            raise RuntimeError(str(result))
        stored += result.get("stored", 0)
        if result.get("still_pending", 0) == 0:
            return stored, 0
    left, _ = remote("memory_embeddings_pending", {"group_id": group, "model": MODEL, "limit": 1})
    return stored, left.get("total_pending", 0) if isinstance(left, dict) else 0


def meaning_search(arguments):
    group = arguments.get("group_id") or default_group()
    query = str(arguments.get("q", "")).strip()
    if not query:
        return "q is required", True
    limit = int(arguments.get("limit", 10))
    also = [str(term) for term in arguments.get("also", []) if str(term).strip()][:8]
    base = {"group_id": group, "q": query, "limit": limit}
    if also:
        base["also"] = also
    note = ""
    if ollama_ready():
        try:
            stored, left = sync(group, budget_seconds=20)
            if stored or left:
                note = f"(embedded {stored} new items{f', {left} still pending' if left else ''}) "
            vector = embed([query], QUERY_PREFIX)[0]
            result, failed = remote("memory_search", {**base, "vector": vector, "model": MODEL})
        except (urllib.error.URLError, RuntimeError) as err:
            note = f"(vectors unavailable: {err}) "
            result, failed = remote("memory_search", base)
    else:
        # No Ollama: still meaning-aware through the related words the AI passed in `also`.
        if not also:
            note = "(tip: pass `also` with related words for better matches) "
        result, failed = remote("memory_search", base)
    if failed:
        return str(result), True
    lines = [f"{note}{result.get('mode', 'keyword')} search in group {group} for: {query}"]
    for hit in result.get("hits", []):
        lines.append(f"- [{hit['kind']} {hit['id']}] ({hit.get('match', '')}) {hit['title']}: {hit['text']}")
    if len(lines) == 1:
        lines.append("No results.")
    return "\n".join(lines), False


TOOLS = [
    {
        "name": "memory_meaning_search",
        "description": ("Search this project's memory by meaning, not only exact words. Pass `also` with related "
                        "words you can think of (synonyms, other names, Hindi/English), e.g. q='login', "
                        "also=['authentication','sign in','otp']. Words match by prefix too. If Ollama runs on this "
                        "PC, vector similarity is added; it is optional. Group defaults to the current project."),
        "inputSchema": {"type": "object", "properties": {
            "q": {"type": "string"},
            "also": {"type": "array", "items": {"type": "string"}, "description": "Related words or phrases, up to 8"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 50},
            "group_id": {"type": "string", "description": "Default: the project folder name"},
        }, "required": ["q"]},
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "memory_embed_sync",
        "description": "Optional: embed vault items that have no vector yet (needs Ollama on this PC; usually automatic).",
        "inputSchema": {"type": "object", "properties": {
            "group_id": {"type": "string", "description": "Default: the project folder name"},
        }},
    },
]


# Tools whose new items belong to the current project when no group_id is given.
FILL_GROUP = {
    "memory_upsert_entity", "memory_upsert_edge", "memory_ingest", "memory_batch", "memory_search",
    "memory_changes_since", "memory_cleanup_report", "memory_suggest", "memory_embeddings_pending",
    "memory_export",
}
# Calls that name an existing item: the server finds the group from that item.
ID_KEYS = ("project_id", "feature_id", "module_id", "entity_id", "winner_id", "old_edge_id")

_REMOTE_TOOLS = None


def remote_tools():
    global _REMOTE_TOOLS
    if _REMOTE_TOOLS is None:
        token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
        reply = post(f"{SERVER}/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
                     {"Authorization": "Bearer " + token}, timeout=15)
        _REMOTE_TOOLS = reply.get("result", {}).get("tools", [])
    return _REMOTE_TOOLS


def forward(name, arguments):
    """Send a vault tool call to the server, filling in this project's group when sensible."""
    arguments = dict(arguments)
    if "group_id" not in arguments and name in FILL_GROUP and not any(key in arguments for key in ID_KEYS):
        arguments["group_id"] = default_group()
    token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
    reply = post(f"{SERVER}/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                   "params": {"name": name, "arguments": arguments}},
                 {"Authorization": "Bearer " + token})
    return reply


def handle(message):
    method, msg_id = message.get("method"), message.get("id")
    if msg_id is None:
        return None  # notification
    params = message.get("params") or {}
    if method == "initialize":
        wanted = params.get("protocolVersion")
        result = {"protocolVersion": wanted if wanted in PROTOCOL_VERSIONS else PROTOCOL_VERSIONS[0],
                  "capabilities": {"tools": {"listChanged": False}},
                  "serverInfo": {"name": "rustgraph", "version": "0.2.0"},
                  "instructions": instructions()}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        try:
            vault = [tool for tool in remote_tools() if tool["name"] not in {t["name"] for t in TOOLS}]
        except Exception as err:  # server unreachable: keep the local tools usable
            print(f"rustgraph: could not list vault tools: {err}", file=sys.stderr)
            vault = []
        result = {"tools": TOOLS + vault}
    elif method == "tools/call":
        name, arguments = params.get("name"), params.get("arguments") or {}
        try:
            if name == "memory_meaning_search":
                text, failed = meaning_search(arguments)
            elif name == "memory_embed_sync":
                group = arguments.get("group_id") or default_group()
                stored, left = sync(group)
                text, failed = f"Embedded {stored} items in group {group}; {left} still pending.", False
            else:
                reply = forward(name, arguments)
                reply["id"] = msg_id
                return reply
        except Exception as err:  # report as a tool error, keep the server alive
            text, failed = f"error: {type(err).__name__}: {err}", True
        result = {"content": [{"type": "text", "text": text}], "isError": failed}
    else:
        return {"jsonrpc": "2.0", "id": msg_id, "error": {"code": -32601, "message": "unsupported method"}}
    return {"jsonrpc": "2.0", "id": msg_id, "result": result}


def instructions():
    project, group = current_project()
    return (f"RustGraph long-term memory. This folder is project '{project}' (group_id '{group}'); tools fill "
            "the group in for new items. Start with memory_project_context(project_id). Prefer memory_batch and "
            "memory_add_feature / memory_add_item / memory_set_status / memory_close_item over many single calls. "
            "Search with memory_meaning_search and pass related words in `also`. memory_suggest proposes facts "
            "from a raw note. The server never runs an AI model; you decide what to store. Never store secrets.")


def serve():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except ValueError:
            reply = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}}
        else:
            reply = handle(message) if isinstance(message, dict) else None
        if reply is not None:
            sys.stdout.write(json.dumps(reply) + "\n")
            sys.stdout.flush()


def main():
    try:
        sys.stdout.reconfigure(encoding="utf-8")
    except Exception:
        pass
    command = sys.argv[1] if len(sys.argv) > 1 else "serve"
    if command == "serve":
        serve()
    elif command == "project":
        project, group = current_project()
        print(f"{project} {group}")
    elif command == "sync":
        if not ollama_ready():
            print("Ollama is not running; nothing embedded.")
            return
        for group in sys.argv[2:] or [default_group()]:
            stored, left = sync(group)
            print(f"{group}: embedded {stored}, pending {left}")
    else:
        print(__doc__)


if __name__ == "__main__":
    main()
