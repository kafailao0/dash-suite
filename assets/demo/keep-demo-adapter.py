#!/usr/bin/env python3
"""Zero-dependency synthetic demo adapter speaking keep-dash JSON-over-stdio protocol v1.

Reads notes from $KEEP_DEMO_DATA or sibling keep-demo-notes.json. Mutations stay in a
session-local temp copy ($KEEP_DEMO_TMP) so the committed fixture JSON is never modified.
"""

from __future__ import annotations

import json
import os
import sys
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

DEFAULT_FIXTURE = Path(__file__).resolve().parent / "keep-demo-notes.json"


def now_rfc3339() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def data_path() -> Path:
    env_path = os.environ.get("KEEP_DEMO_DATA")
    return Path(env_path) if env_path else DEFAULT_FIXTURE


def load_notes() -> list[dict[str, Any]]:
    tmp_env = os.environ.get("KEEP_DEMO_TMP")
    if tmp_env and Path(tmp_env).exists():
        return json.loads(Path(tmp_env).read_text(encoding="utf-8"))
    return json.loads(data_path().read_text(encoding="utf-8"))


def save_notes(notes: list[dict[str, Any]]) -> None:
    tmp_env = os.environ.get("KEEP_DEMO_TMP")
    if tmp_env:
        Path(tmp_env).write_text(json.dumps(notes, indent=2) + "\n", encoding="utf-8")


def find_note(notes: list[dict[str, Any]], note_id: str) -> dict[str, Any]:
    for note in notes:
        if note["id"] == note_id:
            return note
    raise ValueError(f"note not found: {note_id}")


def handle_op(notes: list[dict[str, Any]], op: str, params: dict[str, Any]) -> Any:
    if op == "auth-status":
        return {"authenticated": True, "email": "demo@example.com"}
    if op == "login":
        email = str(params.get("email") or "demo@example.com").strip()
        return {"authenticated": True, "email": email}
    if op == "list":
        return notes
    if op == "get":
        return find_note(notes, str(params["note_id"]))
    if op == "search":
        q = str(params.get("query", "")).strip().lower()
        if not q:
            return notes
        out = []
        for n in notes:
            hay = " ".join(
                [n.get("title", ""), n.get("body", ""), " ".join(n.get("labels", []))]
                + [it.get("text", "") for it in n.get("items", [])]
            ).lower()
            if q in hay:
                out.append(n)
        return out
    if op == "create":
        ts = now_rfc3339()
        items = [
            {"id": f"item-{uuid.uuid4().hex[:8]}", "text": str(it[0]), "checked": bool(it[1])}
            for it in (params.get("items") or [])
        ]
        note = {
            "id": f"demo-{uuid.uuid4().hex[:8]}",
            "title": str(params.get("title", "")),
            "kind": str(params.get("kind", "note")),
            "body": str(params.get("body", "")),
            "items": items,
            "pinned": bool(params.get("pinned", False)),
            "archived": False,
            "trashed": False,
            "color": str(params.get("color", "default")),
            "labels": list(params.get("labels") or []),
            "created_at": ts,
            "updated_at": ts,
        }
        notes.insert(0, note)
        return note
    if op == "update":
        note = find_note(notes, str(params["note_id"]))
        if params.get("title") is not None:
            note["title"] = str(params["title"])
        if params.get("body") is not None:
            note["body"] = str(params["body"])
        if params.get("labels") is not None:
            note["labels"] = list(params["labels"])
        note["updated_at"] = now_rfc3339()
        return note
    if op == "add-item":
        note = find_note(notes, str(params["note_id"]))
        item = {
            "id": f"item-{uuid.uuid4().hex[:8]}",
            "text": str(params.get("text", "")),
            "checked": bool(params.get("checked", False)),
        }
        idx = params.get("index")
        if isinstance(idx, int) and 0 <= idx <= len(note["items"]):
            note["items"].insert(idx, item)
        else:
            note["items"].append(item)
        note["updated_at"] = now_rfc3339()
        return note
    if op == "update-item":
        note = find_note(notes, str(params["note_id"]))
        for it in note["items"]:
            if it["id"] == str(params["item_id"]):
                it["text"] = str(params.get("text", ""))
                break
        note["updated_at"] = now_rfc3339()
        return note
    if op == "remove-item":
        note = find_note(notes, str(params["note_id"]))
        note["items"] = [it for it in note["items"] if it["id"] != str(params["item_id"])]
        note["updated_at"] = now_rfc3339()
        return note
    if op == "set-items-checked":
        note = find_note(notes, str(params["note_id"]))
        updates = {str(k): bool(v) for k, v in (params.get("updates") or [])}
        for it in note["items"]:
            if it["id"] in updates:
                it["checked"] = updates[it["id"]]
        note["updated_at"] = now_rfc3339()
        return note
    if op == "reorder-items":
        note = find_note(notes, str(params["note_id"]))
        order = {str(i): idx for idx, i in enumerate(params.get("item_ids") or [])}
        note["items"].sort(key=lambda it: order.get(it["id"], len(order)))
        note["updated_at"] = now_rfc3339()
        return note
    if op in ("pin", "unpin"):
        note = find_note(notes, str(params["note_id"]))
        note["pinned"] = op == "pin"
        note["updated_at"] = now_rfc3339()
        return note
    if op == "set-color":
        note = find_note(notes, str(params["note_id"]))
        note["color"] = str(params.get("color", "default"))
        note["updated_at"] = now_rfc3339()
        return note
    if op in ("archive", "unarchive"):
        note = find_note(notes, str(params["note_id"]))
        note["archived"] = op == "archive"
        note["updated_at"] = now_rfc3339()
        return note
    if op in ("trash", "untrash"):
        note = find_note(notes, str(params["note_id"]))
        note["trashed"] = op == "trash"
        note["updated_at"] = now_rfc3339()
        return note
    if op == "delete":
        notes[:] = [n for n in notes if n["id"] != str(params["note_id"])]
        return None
    raise ValueError(f"unsupported op: {op}")


def main() -> None:
    raw = sys.stdin.read()
    lines = [line.strip() for line in raw.splitlines() if line.strip()]
    if not lines:
        print(json.dumps({"ok": False, "error": "empty stdin"}))
        return
    try:
        reqs = [json.loads(line) for line in lines]
        notes = load_notes()
        mutated = False
        last = None
        for req in reqs:
            op = str(req.get("op"))
            params = req.get("params") or {}
            if op == "batch":
                nid = str(req["note_id"])
                for step in req.get("steps") or []:
                    kind, val = step.get("step"), step.get("value")
                    if kind == "update-title":
                        last = handle_op(notes, "update", {"note_id": nid, "title": val})
                    elif kind == "remove-items":
                        for iid in val or []:
                            last = handle_op(notes, "remove-item", {"note_id": nid, "item_id": iid})
                    elif kind == "add-item":
                        last = handle_op(notes, "add-item", {"note_id": nid, **val})
                    elif kind == "set-items-checked":
                        last = handle_op(notes, "set-items-checked", {"note_id": nid, "updates": val})
                    elif kind == "update-item":
                        last = handle_op(notes, "update-item", {"note_id": nid, **val})
                    elif kind == "reorder-items":
                        last = handle_op(notes, "reorder-items", {"note_id": nid, "item_ids": val})
                mutated = True
            else:
                last = handle_op(notes, op, params)
                if op not in ("auth-status", "login", "list", "get", "search"):
                    mutated = True
        if mutated:
            save_notes(notes)
        if len(reqs) == 1 and reqs[0].get("op") == "delete":
            print(json.dumps({"ok": True}))
        else:
            print(json.dumps({"ok": True, "data": last}))
    except Exception as exc:
        print(json.dumps({"ok": False, "error": str(exc)}))


if __name__ == "__main__":
    main()
