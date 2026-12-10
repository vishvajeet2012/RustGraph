"""Tests for the hook scripts. Run: python scripts/test_hooks.py (no server needed)."""

import json
import os
import sys
import tempfile
import urllib.error

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import memory_context  # noqa: E402
import memory_reminder as m  # noqa: E402


def transcript(entries):
    handle = tempfile.NamedTemporaryFile("w", delete=False, suffix=".jsonl", encoding="utf-8")
    for entry in entries:
        handle.write(json.dumps(entry) + "\n")
    handle.close()
    return handle.name


def assistant(*parts):
    return {"type": "assistant", "message": {"content": list(parts)}}


def user(content):
    return {"type": "user", "message": {"content": content}}


def text(value):
    return {"type": "text", "text": value}


def tool(name, path=""):
    return {"type": "tool_use", "name": name, "input": {"file_path": path}}


def test_facts_block_with_line_breaks_and_hinglish():
    path = transcript([
        user("fix it"),
        assistant(text("Kaam ho gaya.")),
        assistant(tool("Edit", "C:/repo/a.py")),
        user([{"type": "tool_result", "content": "ok"}]),
        assistant(text("Summary.\n\nFACTS\n- bug | payroll-double | Payroll do baar ginta hai → 18 din.\n- decision | x | because y")),
    ])
    rows = m.parse_facts(m.last_assistant_text(path))
    assert [row[:3] for row in rows] == [
        ("bug", "payroll-double", "Payroll do baar ginta hai → 18 din."),
        ("decision", "x", "because y"),
    ], rows


def test_header_variants_and_code_fence():
    for header in ("FACTS:", "**FACTS:**", "## FACTS", "facts"):
        rows = m.parse_facts(f"intro\n{header}\n```\n- todo | a | b\n```")
        assert [row[:3] for row in rows] == [("todo", "a", "b")], (header, rows)


def test_previous_reply_does_not_leak():
    path = transcript([assistant(text("FACTS:\n- todo | old | o")), user("next"), assistant(text("no facts"))])
    assert m.parse_facts(m.last_assistant_text(path)) == []


def test_long_reply_keeps_its_end():
    path = transcript([assistant(text("x" * 20000 + "\nFACTS:\n- bug | end | kept"))])
    assert [row[:3] for row in m.parse_facts(m.last_assistant_text(path))] == [("bug", "end", "kept")]


def test_text_after_block_ends_it():
    rows = m.parse_facts("FACTS:\n- todo | a | b\nAur kuch?\n- todo | c | d")
    assert [row[:3] for row in rows] == [("todo", "a", "b")]


def test_module_feature_project_fields():
    rows = m.parse_facts(
        "FACTS:\n"
        "- bug | double-count | module=payroll | feature=payable-days | Leave on a Sunday counts twice.\n"
        "- todo | ci | project=rustgraph | Add CI.\n"
        "- decision | plain | A sentence | with a bar in it."
    )
    assert rows[0] == ("bug", "double-count", "Leave on a Sunday counts twice.",
                       {"module": "payroll", "feature": "payable-days"}), rows[0]
    assert rows[1] == ("todo", "ci", "Add CI.", {"project": "rustgraph"}), rows[1]
    assert rows[2] == ("decision", "plain", "A sentence | with a bar in it.", {}), rows[2]
    assert m.node_id("hrms", "mod", "payroll") == "hrms.mod.payroll"
    assert m.node_id("hrms", "mod", "hrms.mod.auth") == "hrms.mod.auth"


def test_scratch_edits_do_not_need_a_reminder():
    scratch = os.path.join(tempfile.gettempdir(), "claude", "x", "scratchpad", "a.cjs")
    assert not m.needs_reminder(list(m.tool_uses(transcript([assistant(tool("Write", scratch))]))))
    project_file = os.path.join("C:" + os.sep, "work", "repo", "a.rs")
    assert m.needs_reminder(list(m.tool_uses(transcript([assistant(tool("Edit", project_file))]))))
    after_write = transcript([assistant(tool("Edit", "C:/r/a.rs"), tool("mcp__rustgraph__memory_add_item"))])
    assert not m.needs_reminder(list(m.tool_uses(after_write)))


def test_vault_down_does_not_block():
    path = transcript([assistant(tool("Edit", "C:/r/a.rs")), assistant(text("FACTS:\n- todo | a | b"))])
    saved_env = os.environ.get("RUSTGRAPH_TOKEN")
    os.environ["RUSTGRAPH_TOKEN"] = "test-token"
    real = memory_context.resolve_project
    memory_context.resolve_project = lambda *args: (_ for _ in ()).throw(urllib.error.URLError("refused"))
    try:
        try:
            m.save_facts(path, "C:/r")
        except m.VaultUnreachable:
            pass
        else:
            raise AssertionError("expected VaultUnreachable")
    finally:
        memory_context.resolve_project = real
        if saved_env is None:
            os.environ.pop("RUSTGRAPH_TOKEN", None)
        else:
            os.environ["RUSTGRAPH_TOKEN"] = saved_env


def test_decisions_are_capped():
    facts = [{"relation_type": "decision", "target_name": f"d{i}", "fact": "f", "created_at": f"2026-12-{i + 1:02d}"}
             for i in range(12)]
    context = {"as_of": "2026-12-07T00:00:00Z", "root": {"entity": {"name": "P", "summary": ""}, "facts": facts, "children": []}}
    out = memory_context.render("p", context, None)
    assert "- d11:" in out and "- d4:" in out and "- d3:" not in out, out
    assert "4 older decisions" in out, out


def test_layout_line_shows_the_chosen_layout():
    def render(facts):
        context = {"as_of": "2026-12-10T00:00:00Z", "root": {"entity": {"name": "P", "summary": ""}, "facts": facts, "children": []}}
        return memory_context.render("p", context, None)

    assert "Layout: not set" in render([])
    layout = {"relation_type": "uses_layout", "target_name": "p layout", "fact": "layout=tree; modules=Frontend, Backend"}
    out = render([layout])
    assert "Layout: tree" in out and "Modules: Frontend, Backend" in out, out
    assert "Other links" not in out, out
    assert "Layout: flat" in render([dict(layout, fact="layout=flat; modules=")])


if __name__ == "__main__":
    tests = [value for name, value in sorted(globals().items()) if name.startswith("test_")]
    for test in tests:
        test()
    print(f"{len(tests)} hook tests passed")
