#!/usr/bin/env python3
"""Generate 100% synthetic demo fixtures for `gdocs-dash --offline` screenshots."""

from __future__ import annotations

import hashlib
import json
import struct
import sys
import zlib
from datetime import datetime, timedelta, timezone
from pathlib import Path


def image_cache_filename(object_id: str) -> str:
    h = hashlib.sha256(object_id.encode()).hexdigest()
    return f"{h[:24]}.img"


def make_synthetic_arch_png(width: int = 720, height: int = 340) -> bytes:
    """Create a crisp Catppuccin Mocha architecture diagram PNG (pure Python stdlib)."""
    bg = (30, 30, 46)
    mantle = (24, 24, 37)
    surface0 = (49, 50, 68)
    surface1 = (69, 71, 90)
    lavender = (180, 190, 254)
    blue = (137, 180, 250)
    mauve = (203, 166, 247)
    teal = (148, 226, 213)
    green = (166, 227, 161)
    peach = (250, 179, 135)
    text = (205, 214, 244)
    subtext = (147, 153, 178)

    pixels = bytearray(width * height * 3)

    def fill_rect(x0: int, y0: int, x1: int, y1: int, color: tuple[int, int, int]) -> None:
        r, g, b = color
        x0, x1 = max(0, x0), min(width, x1)
        y0, y1 = max(0, y0), min(height, y1)
        row_bytes = bytes((r, g, b)) * (x1 - x0)
        for y in range(y0, y1):
            off = (y * width + x0) * 3
            pixels[off : off + len(row_bytes)] = row_bytes

    def stroke_rect(
        x0: int, y0: int, x1: int, y1: int, color: tuple[int, int, int], t: int = 2
    ) -> None:
        fill_rect(x0, y0, x1, y0 + t, color)
        fill_rect(x0, y1 - t, x1, y1, color)
        fill_rect(x0, y0, x0 + t, y1, color)
        fill_rect(x1 - t, y0, x1, y1, color)

    def card(x0: int, y0: int, w: int, h: int, accent: tuple[int, int, int], bars: list[int]) -> None:
        fill_rect(x0, y0, x0 + w, y0 + h, surface0)
        stroke_rect(x0, y0, x0 + w, y0 + h, accent, 2)
        fill_rect(x0, y0, x0 + w, y0 + 7, accent)
        fill_rect(x0 + 14, y0 + 18, x0 + min(w - 14, 118), y0 + 25, text)
        for i, bw in enumerate(bars):
            by = y0 + 36 + i * 14
            if by + 6 < y0 + h - 8:
                fill_rect(x0 + 14, by, x0 + 14 + min(bw, w - 28), by + 6, subtext)

    fill_rect(0, 0, width, height, mantle)
    stroke_rect(10, 10, width - 10, height - 10, surface1, 2)

    # Top title banner
    fill_rect(26, 24, width - 26, 54, bg)
    stroke_rect(26, 24, width - 26, 54, lavender, 2)
    fill_rect(42, 35, 220, 43, lavender)
    fill_rect(width - 130, 33, width - 42, 45, teal)

    # Three service nodes: Drive v3 -> Docs v1 / Sheets v4 -> Terminal
    card(34, 80, 194, 96, blue, [130, 105, 145])
    card(263, 80, 194, 96, green, [140, 118, 128])
    card(492, 80, 194, 96, mauve, [120, 145, 95])

    # Connector arrows
    fill_rect(228, 126, 263, 129, peach)
    fill_rect(457, 126, 492, 129, peach)

    # Bottom sync pipeline bar
    fill_rect(34, 210, width - 34, 306, bg)
    stroke_rect(34, 210, width - 34, 306, surface1, 2)
    for cx in (131, 360, 589):
        fill_rect(cx - 1, 176, cx + 2, 210, lavender)

    bar_colors = [blue, teal, green, peach, mauve]
    for idx, col in enumerate(bar_colors):
        bx = 54 + idx * 124
        bh = 34 + (idx % 3) * 18
        fill_rect(bx, 290 - bh, bx + 96, 290, surface0)
        stroke_rect(bx, 290 - bh, bx + 96, 290, col, 2)
        fill_rect(bx + 10, 290 - bh + 10, bx + 86, 290 - bh + 18, col)

    raw = bytearray()
    stride = width * 3
    for y in range(height):
        raw.append(0)
        raw.extend(pixels[y * stride : (y + 1) * stride])

    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + chunk(b"IEND", b"")
    )


def iso(dt: datetime) -> str:
    return dt.strftime("%Y-%m-%dT%H:%M:%SZ")


def make_file(
    file_id: str,
    name: str,
    kind: str,
    mod_dt: datetime,
    viewed_dt: datetime | None,
    starred: bool,
    shared: bool,
    owned_by_me: bool,
    owner_name: str,
    owner_email: str,
    last_editor_name: str,
    last_editor_email: str,
    last_editor_me: bool,
) -> dict:
    mime = (
        "application/vnd.google-apps.document"
        if kind == "doc"
        else "application/vnd.google-apps.spreadsheet"
    )
    url = (
        f"https://docs.google.com/document/d/{file_id}/edit"
        if kind == "doc"
        else f"https://docs.google.com/spreadsheets/d/{file_id}/edit"
    )
    return {
        "id": file_id,
        "name": name,
        "mime_type": mime,
        "kind": kind,
        "modified_time": iso(mod_dt),
        "viewed_by_me_time": iso(viewed_dt) if viewed_dt else None,
        "shared_with_me_time": iso(mod_dt) if shared and not owned_by_me else None,
        "created_time": iso(mod_dt - timedelta(days=14)),
        "starred": starred,
        "shared": shared,
        "owned_by_me": owned_by_me,
        "owners": [
            {
                "displayName": owner_name,
                "emailAddress": owner_email,
                "permissionId": f"perm-{file_id}",
                "me": owned_by_me,
            }
        ],
        "last_modifying_user": {
            "displayName": last_editor_name,
            "emailAddress": last_editor_email,
            "permissionId": f"ed-{file_id}",
            "me": last_editor_me,
        },
        "web_view_link": url,
        "parents": ["root"],
        "capabilities": {
            "canEdit": True,
            "canComment": True,
            "canShare": owned_by_me,
            "canRename": owned_by_me,
            "canTrash": owned_by_me,
        },
    }


def main() -> None:
    if len(sys.argv) != 2:
        print(f"Usage: {sys.argv[0]} <tmp_xdg_root>", file=sys.stderr)
        sys.exit(1)

    root = Path(sys.argv[1])
    cache_dir = root / "cache" / "gdocs-dash"
    docs_dir = cache_dir / "docs"
    sheets_dir = cache_dir / "sheets"
    images_dir = cache_dir / "images"
    data_dir = root / "data" / "gdocs-dash"
    cfg_dir = root / "config" / "gdocs-dash"

    for d in (cache_dir, docs_dir, sheets_dir, images_dir, data_dir, cfg_dir):
        d.mkdir(parents=True, exist_ok=True)

    now = datetime.now(timezone.utc)

    files = [
        make_file(
            "demo-doc-rfc",
            "Q2 Edge Sync Architecture RFC",
            "doc",
            now - timedelta(minutes=14),
            now - timedelta(hours=3),
            starred=True,
            shared=True,
            owned_by_me=True,
            owner_name="Alex Rivera",
            owner_email="alex@northstar.example",
            last_editor_name="Maya Lin",
            last_editor_email="maya@northstar.example",
            last_editor_me=False,
        ),
        make_file(
            "demo-sheet-budget",
            "FY27 Infrastructure Capacity & Cost Model",
            "sheet",
            now - timedelta(minutes=42),
            now - timedelta(hours=5),
            starred=True,
            shared=True,
            owned_by_me=True,
            owner_name="Alex Rivera",
            owner_email="alex@northstar.example",
            last_editor_name="Devon Park",
            last_editor_email="devon@northstar.example",
            last_editor_me=False,
        ),
        make_file(
            "demo-doc-launch",
            "v2.4 Launch Readiness Checklist",
            "doc",
            now - timedelta(hours=2),
            now - timedelta(hours=1),
            starred=False,
            shared=True,
            owned_by_me=False,
            owner_name="Priya Nair",
            owner_email="priya@northstar.example",
            last_editor_name="Priya Nair",
            last_editor_email="priya@northstar.example",
            last_editor_me=False,
        ),
        make_file(
            "demo-sheet-okrs",
            "Platform Engineering Q2 OKR Tracker",
            "sheet",
            now - timedelta(hours=6),
            now - timedelta(hours=1),
            starred=False,
            shared=True,
            owned_by_me=False,
            owner_name="Maya Lin",
            owner_email="maya@northstar.example",
            last_editor_name="Alex Rivera",
            last_editor_email="alex@northstar.example",
            last_editor_me=True,
        ),
        make_file(
            "demo-doc-runbook",
            "PostgreSQL Failover & PITR Runbook",
            "doc",
            now - timedelta(days=2),
            now - timedelta(days=1),
            starred=True,
            shared=True,
            owned_by_me=True,
            owner_name="Alex Rivera",
            owner_email="alex@northstar.example",
            last_editor_name="Alex Rivera",
            last_editor_email="alex@northstar.example",
            last_editor_me=True,
        ),
        make_file(
            "demo-doc-retro",
            "Q1 Incident Postmortem Archive",
            "doc",
            now - timedelta(days=5),
            now - timedelta(days=3),
            starred=False,
            shared=True,
            owned_by_me=True,
            owner_name="Alex Rivera",
            owner_email="alex@northstar.example",
            last_editor_name="Alex Rivera",
            last_editor_email="alex@northstar.example",
            last_editor_me=True,
        ),
    ]

    doc_comments = [
        {
            "id": "cmt-1",
            "author": {
                "displayName": "Maya Lin",
                "emailAddress": "maya@northstar.example",
                "me": False,
            },
            "content": "@alex Can we keep writeControl.targetRevisionId enabled by default so concurrent edits rebase safely?",
            "createdTime": iso(now - timedelta(minutes=26)),
            "modifiedTime": iso(now - timedelta(minutes=14)),
            "resolved": False,
            "deleted": False,
            "quotedFileContent": {
                "mimeType": "text/plain",
                "value": "optimistic concurrency via targetRevisionId",
            },
            "replies": [
                {
                    "id": "rep-1",
                    "author": {
                        "displayName": "Devon Park",
                        "emailAddress": "devon@northstar.example",
                        "me": False,
                    },
                    "content": "+1 — automatic non-overlapping rebase covers 95% of team edits.",
                    "createdTime": iso(now - timedelta(minutes=14)),
                    "modifiedTime": iso(now - timedelta(minutes=14)),
                    "deleted": False,
                }
            ],
        },
        {
            "id": "cmt-2",
            "author": {
                "displayName": "Priya Nair",
                "emailAddress": "priya@northstar.example",
                "me": False,
            },
            "content": "Let's double-check p99 latency numbers after enabling delta compression.",
            "createdTime": iso(now - timedelta(hours=2)),
            "modifiedTime": iso(now - timedelta(hours=2)),
            "resolved": False,
            "deleted": False,
            "quotedFileContent": {
                "mimeType": "text/plain",
                "value": "14 ms",
            },
            "replies": [],
        },
        {
            "id": "cmt-3",
            "author": {
                "displayName": "Alex Rivera",
                "emailAddress": "alex@northstar.example",
                "me": True,
            },
            "content": "Overall milestone schedule aligns with the Q2 Infrastructure Cost Model sheet.",
            "createdTime": iso(now - timedelta(hours=4)),
            "modifiedTime": iso(now - timedelta(hours=4)),
            "resolved": False,
            "deleted": False,
            "replies": [],
        },
    ]

    sheet_comments = [
        {
            "id": "scmt-1",
            "author": {
                "displayName": "Devon Park",
                "emailAddress": "devon@northstar.example",
                "me": False,
            },
            "content": "@alex Reserved-instance discount drops Compute Q3 by ~12% once approved.",
            "createdTime": iso(now - timedelta(minutes=48)),
            "modifiedTime": iso(now - timedelta(minutes=42)),
            "resolved": False,
            "deleted": False,
            "quotedFileContent": {
                "mimeType": "text/plain",
                "value": "Compute Fleet",
            },
            "replies": [],
        },
        {
            "id": "scmt-2",
            "author": {
                "displayName": "Maya Lin",
                "emailAddress": "maya@northstar.example",
                "me": False,
            },
            "content": "Verified formulas in Total column match Finance forecast.",
            "createdTime": iso(now - timedelta(hours=3)),
            "modifiedTime": iso(now - timedelta(hours=3)),
            "resolved": False,
            "deleted": False,
            "quotedFileContent": {
                "mimeType": "text/plain",
                "value": "$184,200",
            },
            "replies": [],
        },
    ]

    metadata = {
        "lists": {
            "action_recent": {"files": files, "fetched_at": iso(now), "next_page_token": None},
            "owned": {
                "files": [f for f in files if f["owned_by_me"]],
                "fetched_at": iso(now),
                "next_page_token": None,
            },
            "shared": {
                "files": [f for f in files if f["shared"]],
                "fetched_at": iso(now),
                "next_page_token": None,
            },
            "starred": {
                "files": [f for f in files if f["starred"]],
                "fetched_at": iso(now),
                "next_page_token": None,
            },
        },
        "files": {f["id"]: f for f in files},
        "comments": {
            "demo-doc-rfc": {"comments": doc_comments, "fetched_at": iso(now)},
            "demo-sheet-budget": {"comments": sheet_comments, "fetched_at": iso(now)},
            "demo-doc-launch": {
                "comments": [
                    {
                        "id": "lcmt-1",
                        "author": {
                            "displayName": "Priya Nair",
                            "emailAddress": "priya@northstar.example",
                            "me": False,
                        },
                        "content": "Sign-off needed before Friday freeze.",
                        "createdTime": iso(now - timedelta(hours=2)),
                        "modifiedTime": iso(now - timedelta(hours=2)),
                        "resolved": False,
                        "deleted": False,
                        "replies": [],
                    }
                ],
                "fetched_at": iso(now),
            },
        },
        "about": {
            "user": {
                "displayName": "Alex Rivera",
                "emailAddress": "alex@northstar.example",
                "permissionId": "me-1",
                "me": True,
            }
        },
        "changes_page_token": None,
    }
    (cache_dir / "metadata.json").write_text(json.dumps(metadata, indent=2))

    # Snooze one older file so all 3 triage groups render on Dashboard!
    state = {
        "active_tab": "action_recent",
        "type_filter": "all",
        "snoozed": {
            "demo-doc-retro": iso(now + timedelta(days=2)),
        },
        "recent_opened": ["demo-doc-rfc", "demo-sheet-budget"],
        "doc_cursors": {},
        "sheet_cursors": {},
    }
    (data_dir / "state.json").write_text(json.dumps(state, indent=2))

    # Save synthetic embedded PNG for Kitty graphics inline doc rendering
    img_bytes = make_synthetic_arch_png()
    (images_dir / image_cache_filename("kix.arch_diagram_01")).write_bytes(img_bytes)

    # Rich Multi-Tab Google Doc fixture (`demo-doc-rfc`)
    rfc_doc = {
        "documentId": "demo-doc-rfc",
        "title": "Q2 Edge Sync Architecture RFC",
        "revisionId": "rev-demo-42",
        "tabs": [
            {
                "tabProperties": {
                    "tabId": "t.0",
                    "title": "Overview",
                    "index": 0,
                    "nestingLevel": 0,
                },
                "documentTab": {
                    "lists": {
                        "list.1": {
                            "listProperties": {
                                "nestingLevels": [{"glyphType": "GLYPH_TYPE_UNSPECIFIED"}]
                            }
                        }
                    },
                    "inlineObjects": {
                        "kix.arch_diagram_01": {
                            "objectId": "kix.arch_diagram_01",
                            "inlineObjectProperties": {
                                "embeddedObject": {
                                    "title": "Edge Sync Pipeline Topology",
                                    "description": "Drive v3, Docs v1, and Sheets v4 synchronization flow",
                                    "size": {
                                        "width": {"magnitude": 460, "unit": "PT"},
                                        "height": {"magnitude": 215, "unit": "PT"},
                                    },
                                    "imageProperties": {
                                        "contentUri": "https://example.invalid/arch.png"
                                    },
                                }
                            },
                        }
                    },
                    "body": {
                        "content": [
                            {
                                "startIndex": 1,
                                "endIndex": 30,
                                "paragraph": {
                                    "paragraphStyle": {
                                        "namedStyleType": "HEADING_1",
                                        "headingId": "h.overview",
                                    },
                                    "elements": [
                                        {
                                            "textRun": {
                                                "content": "Q2 Edge Sync Architecture RFC\n"
                                            }
                                        }
                                    ],
                                },
                            },
                            {
                                "startIndex": 30,
                                "endIndex": 140,
                                "paragraph": {
                                    "elements": [
                                        {"textRun": {"content": "Authors: "}},
                                        {
                                            "person": {
                                                "personProperties": {
                                                    "name": "Alex Rivera",
                                                    "email": "alex@northstar.example",
                                                }
                                            }
                                        },
                                        {"textRun": {"content": " & "}},
                                        {
                                            "person": {
                                                "personProperties": {
                                                    "name": "Maya Lin",
                                                    "email": "maya@northstar.example",
                                                }
                                            }
                                        },
                                        {"textRun": {"content": "  ·  Target: "}},
                                        {
                                            "dateElement": {
                                                "dateElementProperties": {
                                                    "displayText": "May 15, 2027"
                                                }
                                            }
                                        },
                                        {"textRun": {"content": "  ·  Budget: "}},
                                        {
                                            "richLink": {
                                                "richLinkProperties": {
                                                    "title": "FY27 Capacity & Cost Model",
                                                    "uri": "https://docs.google.com/spreadsheets/d/demo-sheet-budget/edit#gid=0",
                                                }
                                            }
                                        },
                                        {"textRun": {"content": "\n"}},
                                    ]
                                },
                            },
                            {
                                "startIndex": 140,
                                "endIndex": 270,
                                "paragraph": {
                                    "elements": [
                                        {
                                            "textRun": {
                                                "content": "This proposal introduces surgical UTF-16 batch updates with optimistic concurrency via targetRevisionId and "
                                            }
                                        },
                                        {
                                            "textRun": {
                                                "content": "manual reloads",
                                                "suggestedDeletionIds": ["sug.1"],
                                            }
                                        },
                                        {
                                            "textRun": {
                                                "content": "automatic non-overlapping rebasing",
                                                "suggestedInsertionIds": ["sug.2"],
                                            }
                                        },
                                        {
                                            "textRun": {
                                                "content": " across collaborative terminal clients.\n"
                                            }
                                        },
                                    ]
                                },
                            },
                            {
                                "startIndex": 270,
                                "endIndex": 292,
                                "paragraph": {
                                    "paragraphStyle": {
                                        "namedStyleType": "HEADING_2",
                                        "headingId": "h.benchmarks",
                                    },
                                    "elements": [
                                        {"textRun": {"content": "Latency & Sync Targets\n"}}
                                    ],
                                },
                            },
                            {
                                "startIndex": 292,
                                "endIndex": 480,
                                "table": {
                                    "rows": 4,
                                    "columns": 3,
                                    "tableRows": [
                                        {
                                            "tableCells": [
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "Operation\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "Current p99\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "Q2 Target\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                            ]
                                        },
                                        {
                                            "tableCells": [
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "Cold Doc Open (cached)\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "42 ms\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "14 ms\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                            ]
                                        },
                                        {
                                            "tableCells": [
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "Surgical batchUpdate\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "310 ms\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "165 ms\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                            ]
                                        },
                                        {
                                            "tableCells": [
                                                {
                                                    "tableCellStyle": {"columnSpan": 2},
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {
                                                                        "textRun": {
                                                                            "content": "Merged Summary: 100% Public Workspace APIs\n"
                                                                        }
                                                                    }
                                                                ]
                                                            }
                                                        }
                                                    ],
                                                },
                                                {
                                                    "content": [
                                                        {
                                                            "paragraph": {
                                                                "elements": [
                                                                    {"textRun": {"content": "Zero Hacks\n"}}
                                                                ]
                                                            }
                                                        }
                                                    ]
                                                },
                                            ]
                                        },
                                    ],
                                },
                            },
                            {
                                "startIndex": 480,
                                "endIndex": 505,
                                "paragraph": {
                                    "paragraphStyle": {
                                        "namedStyleType": "HEADING_2",
                                        "headingId": "h.diagram",
                                    },
                                    "elements": [
                                        {"textRun": {"content": "System Topology Diagram\n"}}
                                    ],
                                },
                            },
                            {
                                "startIndex": 505,
                                "endIndex": 507,
                                "paragraph": {
                                    "elements": [
                                        {
                                            "inlineObjectElement": {
                                                "inlineObjectId": "kix.arch_diagram_01"
                                            }
                                        },
                                        {"textRun": {"content": "\n"}},
                                    ]
                                },
                            },
                            {
                                "startIndex": 507,
                                "endIndex": 595,
                                "paragraph": {
                                    "bullet": {"listId": "list.1", "nestingLevel": 0},
                                    "elements": [
                                        {
                                            "textRun": {
                                                "content": "Preserve opaque Smart Chips, footnotes, and drawings untouched on save.\n"
                                            }
                                        }
                                    ],
                                },
                            },
                        ]
                    },
                },
            },
            {
                "tabProperties": {
                    "tabId": "t.1",
                    "title": "Rollout Plan",
                    "index": 1,
                    "nestingLevel": 0,
                },
                "documentTab": {
                    "body": {
                        "content": [
                            {
                                "startIndex": 1,
                                "endIndex": 20,
                                "paragraph": {
                                    "paragraphStyle": {"namedStyleType": "HEADING_1"},
                                    "elements": [{"textRun": {"content": "Phased Rollout Plan\n"}}],
                                },
                            },
                            {
                                "startIndex": 20,
                                "endIndex": 85,
                                "paragraph": {
                                    "elements": [
                                        {
                                            "textRun": {
                                                "content": "Stage 1: Internal dogfooding across engineering workspaces.\n"
                                            }
                                        }
                                    ]
                                },
                            },
                        ]
                    }
                },
            },
        ],
    }
    (docs_dir / "demo-doc-rfc.json").write_text(json.dumps(rfc_doc, indent=2))

    # Rich Multi-Tab Google Sheet fixture (`demo-sheet-budget`)
    def cell(
        disp: str,
        *,
        num: float | None = None,
        formula: str | None = None,
        bold: bool = False,
        bg: tuple[float, float, float] | None = None,
        note: str | None = None,
        link: str | None = None,
        dropdown: list[str] | None = None,
        checkbox: bool | None = None,
    ) -> dict:
        c: dict = {"formattedValue": disp}
        if checkbox is not None:
            c["formattedValue"] = "TRUE" if checkbox else "FALSE"
            c["userEnteredValue"] = {"boolValue": checkbox}
            c["effectiveValue"] = {"boolValue": checkbox}
            c["dataValidation"] = {
                "condition": {"type": "BOOLEAN"},
                "showCustomUi": True,
            }
        elif formula:
            c["userEnteredValue"] = {"formulaValue": formula}
            if num is not None:
                c["effectiveValue"] = {"numberValue": num}
            else:
                c["effectiveValue"] = {"stringValue": disp}
        elif num is not None:
            c["userEnteredValue"] = {"numberValue": num}
            c["effectiveValue"] = {"numberValue": num}
        else:
            c["userEnteredValue"] = {"stringValue": disp}
            c["effectiveValue"] = {"stringValue": disp}
        if dropdown:
            c["dataValidation"] = {
                "condition": {
                    "type": "ONE_OF_LIST",
                    "values": [{"userEnteredValue": v} for v in dropdown],
                },
                "showCustomUi": True,
            }
        fmt: dict = {}
        if bg:
            fmt["backgroundColor"] = {"red": bg[0], "green": bg[1], "blue": bg[2]}
        if bold:
            fmt["textFormat"] = {"bold": True}
        if fmt:
            c["effectiveFormat"] = fmt
        if note:
            c["note"] = note
        if link:
            c["hyperlink"] = link
        return c

    status_opts = ["On Track", "Approved", "In Review", "Blocked"]
    hdr_blue = (0.81, 0.89, 0.96)
    soft_green = (0.85, 0.92, 0.83)
    soft_amber = (0.99, 0.90, 0.80)
    soft_rose = (0.96, 0.80, 0.80)
    soft_gray = (0.90, 0.91, 0.94)

    budget_sheet = {
        "spreadsheetId": "demo-sheet-budget",
        "properties": {"title": "FY27 Infrastructure Capacity & Cost Model"},
        "sheets": [
            {
                "properties": {
                    "sheetId": 0,
                    "title": "Summary",
                    "index": 0,
                    "gridProperties": {
                        "rowCount": 120,
                        "columnCount": 8,
                        "frozenRowCount": 2,
                        "frozenColumnCount": 1,
                    },
                },
                "merges": [
                    {
                        "sheetId": 0,
                        "startRowIndex": 0,
                        "endRowIndex": 1,
                        "startColumnIndex": 0,
                        "endColumnIndex": 7,
                    }
                ],
                "data": [
                    {
                        "startRow": 0,
                        "startColumn": 0,
                        "rowData": [
                            {
                                "values": [
                                    cell(
                                        "FY27 Cloud Infrastructure Forecast (USD)",
                                        bold=True,
                                        bg=hdr_blue,
                                    )
                                ]
                            },
                            {
                                "values": [
                                    cell("Cost Center", bold=True, bg=soft_gray),
                                    cell("Q1 Actual", bold=True, bg=soft_gray),
                                    cell("Q2 Plan", bold=True, bg=soft_gray),
                                    cell("Q3 Forecast", bold=True, bg=soft_gray),
                                    cell("FY Total", bold=True, bg=soft_gray),
                                    cell("Status", bold=True, bg=soft_gray),
                                    cell("Sign-off", bold=True, bg=soft_gray),
                                ]
                            },
                            {
                                "values": [
                                    cell(
                                        "Compute Fleet",
                                        bold=True,
                                        note="Includes spot fallback savings & 1-yr committed-use discount starting Q3.",
                                        link="https://docs.google.com/document/d/demo-doc-rfc/edit",
                                    ),
                                    cell("$46,500", num=46500),
                                    cell("$48,200", num=48200),
                                    cell("$44,800", num=44800, bg=soft_green),
                                    cell(
                                        "$139,500",
                                        num=139500,
                                        formula="=SUM(B3:D3)",
                                        bold=True,
                                    ),
                                    cell("On Track", dropdown=status_opts),
                                    cell("", checkbox=True),
                                ]
                            },
                            {
                                "values": [
                                    cell("Primary Postgres HA"),
                                    cell("$18,400", num=18400),
                                    cell("$19,100", num=19100),
                                    cell("$19,600", num=19600),
                                    cell("$57,100", num=57100, formula="=SUM(B4:D4)", bold=True),
                                    cell("Approved", dropdown=status_opts),
                                    cell("", checkbox=True),
                                ]
                            },
                            {
                                "values": [
                                    cell("Observability & Logs"),
                                    cell("$12,900", num=12900),
                                    cell("$14,200", num=14200, bg=soft_amber),
                                    cell("$13,500", num=13500),
                                    cell("$40,600", num=40600, formula="=SUM(B5:D5)", bold=True),
                                    cell("In Review", dropdown=status_opts),
                                    cell("", checkbox=False),
                                ]
                            },
                            {
                                "values": [
                                    cell("Edge CDN & Egress"),
                                    cell("$9,800", num=9800),
                                    cell("$11,400", num=11400),
                                    cell("$14,900", num=14900, bg=soft_rose),
                                    cell("$36,100", num=36100, formula="=SUM(B6:D6)", bold=True),
                                    cell("Blocked", dropdown=status_opts),
                                    cell("", checkbox=False),
                                ]
                            },
                            {
                                "values": [
                                    cell("Object Storage & Backups"),
                                    cell("$6,100", num=6100),
                                    cell("$6,400", num=6400),
                                    cell("$6,700", num=6700),
                                    cell("$19,200", num=19200, formula="=SUM(B7:D7)", bold=True),
                                    cell("Approved", dropdown=status_opts),
                                    cell("", checkbox=True),
                                ]
                            },
                            {
                                "values": [
                                    cell("TOTAL", bold=True, bg=hdr_blue),
                                    cell("$93,700", num=93700, formula="=SUM(B3:B7)", bold=True, bg=hdr_blue),
                                    cell("$99,300", num=99300, formula="=SUM(C3:C7)", bold=True, bg=hdr_blue),
                                    cell("$99,500", num=99500, formula="=SUM(D3:D7)", bold=True, bg=hdr_blue),
                                    cell("$184,200", num=184200, formula="=SUM(E3:E7)", bold=True, bg=hdr_blue),
                                    cell("-2.4% vs FY26", bold=True, bg=hdr_blue),
                                    cell("3/5", bold=True, bg=hdr_blue),
                                ]
                            },
                        ],
                    }
                ],
            },
            {
                "properties": {
                    "sheetId": 101,
                    "title": "Headcount",
                    "index": 1,
                    "gridProperties": {
                        "rowCount": 40,
                        "columnCount": 6,
                        "frozenRowCount": 1,
                        "frozenColumnCount": 0,
                    },
                },
                "merges": [],
                "data": [
                    {
                        "startRow": 0,
                        "startColumn": 0,
                        "rowData": [
                            {
                                "values": [
                                    cell("Team", bold=True, bg=soft_gray),
                                    cell("Q1", bold=True, bg=soft_gray),
                                    cell("Q2", bold=True, bg=soft_gray),
                                ]
                            },
                            {
                                "values": [
                                    cell("Core Platform"),
                                    cell("8", num=8),
                                    cell("10", num=10),
                                ]
                            },
                        ],
                    }
                ],
            },
            {
                "properties": {
                    "sheetId": 202,
                    "title": "Assumptions",
                    "index": 2,
                    "gridProperties": {
                        "rowCount": 40,
                        "columnCount": 4,
                        "frozenRowCount": 1,
                        "frozenColumnCount": 0,
                    },
                },
                "merges": [],
                "data": [],
            },
        ],
    }
    (sheets_dir / "demo-sheet-budget.json").write_text(json.dumps(budget_sheet, indent=2))


if __name__ == "__main__":
    main()
