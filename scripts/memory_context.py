"""Claude Code SessionStart hook: print this project's memory from the RustGraph vault.

Whatever this prints goes into the AI's context at session start, so the user does not
have to explain the project again. It only reads from the server. It never fails the
session: on any error it prints one short line and exits 0.

Environment:
  RUSTGRAPH_TOKEN    bearer token (required)
  RUSTGRAPH_URL      default http://127.0.0.1:8080
  RUSTGRAPH_PROJECT  project entity id; default is the project folder name, lowercased
  RUSTGRAPH_GROUP    group id; default comes from memory_link_folder, else the project id
"""

import datetime
import json
import os
import sys
import urllib.request

TIMEOUT_SECONDS = 8
CHANGE_WINDOW_DAYS = 7
RECENT_SESSIONS = 3
OUTPUT_LIMIT = 9000
PER_MODULE_ITEMS = 5      # open bugs/todos/tests shown under each module; the rest are counted
UNSORTED_ITEMS = 12       # project-level items (not hung on a module) shown per kind
DECISIONS_SHOWN = 8       # newest decisions shown; the rest are counted so the brief does not grow forever
ITEM_RELATIONS = [("bug", "bug"), ("todo", "todo"), ("test", "test")]  # Claude Code persists larger hook output to a file and shows a 2 KB preview


def call(url, token, name, arguments):
    body = json.dumps(
        {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
         "params": {"name": name, "arguments": arguments}}
    ).encode()
    request = urllib.request.Request(
        url.rstrip("/") + "/mcp",
        body,
        {"Authorization": "Bearer " + token, "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as response:
        reply = json.loads(response.read())
    if "error" in reply:
        raise RuntimeError("server does not support " + name + "; deploy the new build")
    result = reply.get("result", {})
    text = "".join(part.get("text", "") for part in result.get("content", []))
    return text, bool(result.get("isError"))


def main():
    token = os.environ.get("RUSTGRAPH_TOKEN", "").strip()
    if not token:
        print("RustGraph memory: RUSTGRAPH_TOKEN is not set. Ask the user for the vault token once. Do not invent one and do not write it into AGENTS.md or CLAUDE.md. The vault address comes from RUSTGRAPH_URL (default http://127.0.0.1:8080).")
        return
    url = os.environ.get("RUSTGRAPH_URL", "http://127.0.0.1:8080")
    project_dir = os.environ.get("CLAUDE_PROJECT_DIR") or os.getcwd()
    project, group = resolve_project(url, token, project_dir)
    since = (datetime.datetime.now(datetime.timezone.utc)
             - datetime.timedelta(days=CHANGE_WINDOW_DAYS)).strftime("%Y-%m-%dT%H:%M:%SZ")

    context, failed = call(url, token, "memory_project_context",
                           {"project_id": project, "group_id": group, "format": "json"})
    if failed:
        print(f"RustGraph memory: no project '{project}' for folder {project_dir}. "
              f"If this folder belongs to an existing project, call memory_link_folder(folder, project_id) once. "
              f"Otherwise create it with memory_upsert_entity (id={project}, entity_type=project, group_id={group}) "
              f"and add modules and features with memory_add_module / memory_add_feature.")
        return
    changes, changes_failed = call(url, token, "memory_changes_since",
                                   {"since": since, "project_id": project, "group_id": group,
                                    "format": "json"})
    feed = None if changes_failed else json.loads(changes)
    print(render(project, json.loads(context), feed))


def resolve_project(url, token, folder):
    """(project_id, group_id): env override, else the folder link on the server, else the folder name."""
    fallback = os.path.basename(os.path.normpath(folder)).lower()
    project, group = os.environ.get("RUSTGRAPH_PROJECT"), os.environ.get("RUSTGRAPH_GROUP")
    if not project or not group:
        try:
            found, failed = call(url, token, "memory_resolve_folder", {"folder": folder})
            found = json.loads(found) if not failed else {}
            if found.get("found"):
                project = project or found["project_id"]
                group = group or found["group_id"]
        except Exception:
            pass
    project = project or fallback
    return project, group or project


def start_embed_sync(project_dir, group):
    """Embed new vault items in the background so optional vector search stays current.
    Detached: the session never waits for it. Needs Ollama; silently skipped otherwise."""
    script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "rustgraph_local.py")
    if not os.path.exists(script):
        return
    import subprocess
    flags = 0
    if os.name == "nt":
        flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW
    try:
        subprocess.Popen([sys.executable, script, "sync", group], cwd=project_dir,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                         creationflags=flags, close_fds=True)
    except OSError:
        pass


def cut(text, limit):
    """One line, at most `limit` characters."""
    text = " ".join(str(text or "").split())
    return text if len(text) <= limit else text[: limit - 1] + "…"


def layout_line(fact):
    """How this project files things, from its uses_layout fact ("layout=tree; modules=A, B")."""
    if not fact:
        return ("Layout: not set. Ask the user how to organise this project and call memory_set_layout once "
                "(recommended: layout=\"tree\" with the main parts as modules).")
    parts = dict(part.strip().split("=", 1) for part in fact["fact"].split(";") if "=" in part)
    kind = parts.get("layout", "tree").strip()
    if kind == "flat":
        return "Layout: flat. Hang todos, bugs, decisions and tests on the project; no modules or features."
    modules = parts.get("modules", "").strip() or "any"
    return (f"Layout: tree (project -> module -> feature -> test/bug/decision/todo). Modules: {modules}. "
            "Put features under these modules and items on a feature or module.")


def render(project, context, feed):
    """A compact brief. Claude Code shows only ~2 KB of hook output larger than ~10 KB,
    so this stays under OUTPUT_LIMIT and points to the full tool for details."""
    root = context["root"]
    lines = [
        f"<rustgraph-memory project=\"{project}\" as_of=\"{context['as_of'][:10]}\">",
        f"{root['entity']['name']}: {cut(root['entity'].get('summary'), 400)}",
    ]
    def items_of(facts):
        return [fact for fact in facts if fact["relation_type"] in dict(ITEM_RELATIONS)]

    def item_lines(facts, cap, indent):
        out = [f"{indent}- {fact['relation_type']}: {fact['target_name']}: {cut(fact['fact'], 160)}" for fact in facts[:cap]]
        if len(facts) > cap:
            out.append(f"{indent}- … {len(facts) - cap} more (memory_project_context)")
        return out

    groups = {}
    for fact in root["facts"]:
        groups.setdefault(fact["relation_type"], []).append(fact)
    lines.append(layout_line(groups.pop("uses_layout", [None])[0]))
    lines.append("\nModules (status, then open bugs/todos/tests hung on the module or its features):")
    for module in root["children"]:
        features = []
        module_items = items_of(module["facts"])
        for feature in module["children"]:
            status = next((f["fact"] for f in feature["facts"] if f["relation_type"] == "status"), "")
            features.append(f"{feature['entity']['name']} — {cut(status, 110)}" if status else feature["entity"]["name"])
            module_items += [dict(fact, target_name=f"{feature['entity']['name']} › {fact['target_name']}")
                             for fact in items_of(feature["facts"])]
        if features:
            lines.append(f"- {module['entity']['name']}: " + " | ".join(features))
        else:
            lines.append(f"- {module['entity']['name']}: {cut(module['entity'].get('summary'), 110)}")
        lines += item_lines(module_items, PER_MODULE_ITEMS, "  ")
    for relation, title in [("bug", "Unsorted open bugs (not on a module; pass module_id)"),
                            ("todo", "Unsorted open todos"), ("test", "Unsorted tests")]:
        if relation in groups:
            lines.append(f"\n{title}:")
            lines += item_lines(groups.pop(relation), UNSORTED_ITEMS, "")
    if "decision" in groups:
        lines.append("\nDecisions:")
        decisions = sorted(groups.pop("decision"), key=lambda fact: fact.get("created_at", ""), reverse=True)
        lines += [f"- {fact['target_name']}: {cut(fact['fact'], 220)}" for fact in decisions[:DECISIONS_SHOWN]]
        if len(decisions) > DECISIONS_SHOWN:
            lines.append(f"- … {len(decisions) - DECISIONS_SHOWN} older decisions (memory_project_context)")
    other = [fact for facts in groups.values() for fact in facts]
    if other:
        lines.append("\nOther links:")
        lines += [f"- {fact['relation_type']} {fact['target_name']}: {cut(fact['fact'], 140)}" for fact in other]
    if feed:
        episodes = feed.get("episodes", [])[-RECENT_SESSIONS:]
        if episodes:
            lines.append(f"\nRecent sessions (last {len(episodes)}):")
            lines += [f"- {ep['reference_time'][:10]}: {cut(ep['content'], 350)}" for ep in episodes]
        lines.append(f"\nLast {CHANGE_WINDOW_DAYS} days: {len(feed.get('facts_added', []))} facts added, "
                     f"{len(feed.get('facts_ended', []))} ended.")
    lines.append(
        f"\nGroup for this project: group_id=\"{context['root']['entity'].get('group_id', project)}\" "
        "(personal facts are in group \"default\"). "
        f"For edge ids and full text call memory_project_context(project_id=\"{project}\"); "
        "use memory_changes_since for history. Keep memory current: memory_supersede when a fact "
        "changes, memory_upsert_* for new things, memory_ingest a session log at the end.")
    text = "\n".join(lines)
    if len(text) > OUTPUT_LIMIT:
        text = text[: OUTPUT_LIMIT - 120] + "\n… (trimmed; call memory_project_context for the rest)"
    return text + "\n</rustgraph-memory>"


if __name__ == "__main__":
    try:
        sys.stdout.reconfigure(encoding="utf-8")  # Windows pipes default to cp1252
    except Exception:
        pass
    try:
        main()
    except Exception as err:  # never block the session
        print(f"RustGraph memory: could not load ({type(err).__name__}: {err}).")
    sys.exit(0)
