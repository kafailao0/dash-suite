#!/usr/bin/env python3
"""Generate 100% synthetic demo fixtures for `drive-dash --offline` screenshots."""

from __future__ import annotations

import hashlib
import json
import os
import struct
import sys
import zlib
from pathlib import Path


def blob_filename(file_id: str, modified_ts: int, kind: str) -> str:
    h = hashlib.sha256(f"{file_id}:{modified_ts}:{kind}".encode()).hexdigest()
    return f"{h[:24]}_{kind}.bin"


def make_synthetic_diagram_png(width: int = 760, height: int = 480) -> bytes:
    """Create a sleek Catppuccin Mocha synthetic architecture diagram PNG (pure stdlib)."""
    bg = (30, 30, 46)       # Mocha Base
    mantle = (24, 24, 37)   # Mocha Mantle
    surface0 = (49, 50, 68)
    surface1 = (69, 71, 90)
    lavender = (180, 190, 254)
    blue = (137, 180, 250)
    mauve = (203, 166, 247)
    teal = (148, 226, 213)
    green = (166, 227, 161)
    peach = (250, 179, 135)
    yellow = (249, 226, 175)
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

    def draw_card(
        x0: int, y0: int, w: int, h: int, accent: tuple[int, int, int], bars: list[int]
    ) -> None:
        fill_rect(x0, y0, x0 + w, y0 + h, surface0)
        stroke_rect(x0, y0, x0 + w, y0 + h, accent, 2)
        fill_rect(x0, y0, x0 + w, y0 + 8, accent)
        # Simulated title + content bars
        fill_rect(x0 + 16, y0 + 22, x0 + min(w - 16, 120), y0 + 30, text)
        for idx, bar_w in enumerate(bars):
            by = y0 + 44 + idx * 16
            if by + 8 < y0 + h - 8:
                fill_rect(x0 + 16, by, x0 + 16 + min(bar_w, w - 32), by + 7, subtext)

    # Background canvas + outer frame
    fill_rect(0, 0, width, height, mantle)
    stroke_rect(12, 12, width - 12, height - 12, surface1, 2)

    # Header bar
    fill_rect(28, 28, width - 28, 62, bg)
    stroke_rect(28, 28, width - 28, 62, lavender, 2)
    fill_rect(44, 40, 210, 50, lavender)
    fill_rect(226, 42, 340, 48, subtext)
    fill_rect(width - 140, 38, width - 44, 52, teal)

    # Top tier: 3 TUI apps (gmail-dash, drive-dash, keep-dash)
    draw_card(36, 92, 210, 114, blue, [145, 110, 160])
    draw_card(275, 92, 210, 114, teal, [155, 125, 140])
    draw_card(514, 92, 210, 114, yellow, [135, 160, 100])

    # Connector lines to middle shared crates
    for cx in (141, 380, 619):
        fill_rect(cx - 1, 206, cx + 2, 240, surface1)
    fill_rect(141, 238, 619, 241, lavender)
    fill_rect(220, 240, 223, 272, mauve)
    fill_rect(540, 240, 543, 272, green)

    # Middle tier: dash-ui + dash-auth
    draw_card(64, 272, 312, 92, mauve, [230, 175])
    draw_card(404, 272, 292, 92, green, [215, 165])

    # Bottom tier: Google APIs / Terminal Protocols bar
    fill_rect(220, 364, 223, 392, peach)
    fill_rect(540, 364, 543, 392, blue)
    fill_rect(64, 392, width - 64, 444, bg)
    stroke_rect(64, 392, width - 64, 444, surface1, 2)
    pills = [
        (84, 150, blue),
        (254, 140, teal),
        (414, 130, peach),
        (564, 112, green),
    ]
    for px, pw, col in pills:
        fill_rect(px, 408, px + pw, 428, surface0)
        stroke_rect(px, 408, px + pw, 428, col, 2)
        fill_rect(px + 12, 415, px + pw - 14, 421, col)

    # Encode PNG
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


def item(
    item_id: str,
    name: str,
    mime: str,
    modified: str,
    size: int | None = None,
    starred: bool = False,
    shared: bool = False,
    parents: list[str] | None = None,
    owner: str = "me",
    has_thumb: bool = False,
) -> dict:
    owners = (
        [{"display_name": "Alex Demo", "email_address": "demo@example.com", "me": True}]
        if owner == "me"
        else [{"display_name": owner, "email_address": f"{owner.split()[0].lower()}@example.com", "me": False}]
    )
    url = (
        f"https://drive.google.com/drive/folders/{item_id}"
        if mime == "application/vnd.google-apps.folder"
        else f"https://drive.google.com/file/d/{item_id}/view"
    )
    return {
        "id": item_id,
        "name": name,
        "mime_type": mime,
        "size": size,
        "modified_time": modified,
        "created_time": "2026-06-15T10:00:00Z",
        "starred": starred,
        "trashed": False,
        "shared": shared,
        "owners": owners,
        "parents": parents or ["root"],
        "web_view_link": url,
        "thumbnail_link": f"https://lh3.googleusercontent.com/demo/{item_id}=s800" if has_thumb else None,
        "has_thumbnail": has_thumb,
        "md5_checksum": None,
        "description": None,
        "drive_id": None,
        "is_shared_drive": False,
        "shortcut_details": None,
        "capabilities": {
            "can_edit": True,
            "can_delete": True,
            "can_trash": True,
            "can_rename": True,
            "can_share": True,
            "can_download": True,
            "can_add_children": True,
        },
    }


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("Usage: drive-demo-setup.py <tmp_root>")

    root = Path(sys.argv[1])
    cache_dir = root / "cache" / "drive-dash"
    blob_dir = cache_dir / "blobs"
    data_dir = root / "data" / "drive-dash"
    config_dir = root / "config" / "drive-dash"
    for d in (blob_dir, data_dir, config_dir):
        d.mkdir(parents=True, exist_ok=True)

    # Unix timestamps matching the ISO modified_time strings below
    ts_sheet = 1798025400   # 2026-12-23T11:30:00Z
    ts_doc = 1798111800     # 2026-12-24T11:30:00Z
    ts_img = 1798200000     # 2026-12-25T12:00:00Z
    ts_rs = 1798190000      # 2026-12-25T09:13:20Z
    ts_md = 1798210000      # 2026-12-25T14:46:40Z

    my_drive_items = [
        item("fld_arch", "Architecture", "application/vnd.google-apps.folder", "2026-12-18T14:20:00Z", shared=True),
        item("fld_design", "Design Assets", "application/vnd.google-apps.folder", "2026-12-21T09:45:00Z", shared=True),
        item("fld_eng", "Engineering", "application/vnd.google-apps.folder", "2026-12-26T16:10:00Z", starred=True, shared=True),
        item("fld_fin", "Finance", "application/vnd.google-apps.folder", "2026-11-04T12:00:00Z"),
        item("fld_prod", "Product Specs", "application/vnd.google-apps.folder", "2026-12-12T18:30:00Z", shared=True),
        item("fld_res", "Research", "application/vnd.google-apps.folder", "2026-10-19T08:15:00Z"),
        item("doc_handbook", "Team Handbook", "application/vnd.google-apps.document", "2026-12-22T15:05:00Z", shared=True),
        item("xls_budget", "Annual Budget 2027", "application/vnd.google-apps.spreadsheet", "2026-12-20T11:12:00Z", size=18432, shared=True),
    ]

    eng_items = [
        item("fld_bench", "Benchmarks", "application/vnd.google-apps.folder", "2026-12-22T10:00:00Z", parents=["fld_eng"]),
        item("fld_rfcs", "RFCs", "application/vnd.google-apps.folder", "2026-12-24T17:40:00Z", parents=["fld_eng"], shared=True),
        item("img_arch", "architecture-diagram.png", "image/png", "2026-12-25T12:00:00Z", size=48230, starred=True, shared=True, parents=["fld_eng"], has_thumb=True),
        item("xls_bench", "Q4_Benchmarks", "application/vnd.google-apps.spreadsheet", "2026-12-23T11:30:00Z", size=14200, starred=True, shared=True, parents=["fld_eng"]),
        item("doc_plan", "Q4_Release_Plan", "application/vnd.google-apps.document", "2026-12-24T11:30:00Z", starred=True, shared=True, parents=["fld_eng"]),
        item("md_check", "release-checklist.md", "text/markdown", "2026-12-25T14:46:40Z", size=4812, parents=["fld_eng"]),
        item("pdf_audit", "security-audit-2026.pdf", "application/pdf", "2026-11-28T09:15:00Z", size=1284096, parents=["fld_eng"]),
        item("ppt_sprint", "Sprint 42 Review", "application/vnd.google-apps.presentation", "2026-12-19T16:20:00Z", shared=True, parents=["fld_eng"]),
        item("rs_sync", "sync-engine.rs", "text/plain", "2026-12-25T09:13:20Z", size=9640, parents=["fld_eng"]),
        item("md_cjk", "季度路线图.md", "text/markdown", "2026-12-25T14:46:40Z", size=3120, shared=True, parents=["fld_eng"]),
    ]

    all_items = {it["id"]: it for it in my_drive_items + eng_items}

    metadata = {
        "folders": {
            "root": {
                "items": my_drive_items,
                "fetched_at": "2026-12-27T07:00:00Z",
                "next_page_token": None,
            },
            "fld_eng": {
                "items": eng_items,
                "fetched_at": "2026-12-27T07:00:00Z",
                "next_page_token": None,
            },
            "__starred__": {
                "items": [it for it in my_drive_items + eng_items if it["starred"]],
                "fetched_at": "2026-12-27T07:00:00Z",
                "next_page_token": None,
            },
        },
        "items": all_items,
        "about": {
            "user_email": "demo@example.com",
            "display_name": "Alex Demo",
            "storage_usage": 45_956_150_067,
            "storage_limit": 214_748_364_800,
        },
    }
    (cache_dir / "metadata.json").write_text(json.dumps(metadata, indent=2))

    # Start positioned inside My Drive > Engineering with Q4_Benchmarks highlighted
    state = {
        "active_root": "MyDrive",
        "sort": {"key": "Name", "reverse": False, "dirs_first": True},
        "root_tabs": {
            "MyDrive": {
                "stack": [
                    {"id": "root", "name": "My Drive"},
                    {"id": "fld_eng", "name": "Engineering"},
                ],
                "cursor_by_folder": {
                    "root": "fld_eng",
                    "fld_eng": "xls_bench",
                },
            }
        },
    }
    (data_dir / "state.json").write_text(json.dumps(state, indent=2))

    # Write pre-cached blobs for offline rich previews
    csv_text = "\n".join(
        [
            "Benchmark,v0.1.0,v0.2.0,Delta,Status",
            "Cold startup,48 ms,29 ms,-39.6%,PASS",
            "Folder list (150 items),182 ms,94 ms,-48.4%,PASS",
            "Cached folder switch,1.8 ms,0.6 ms,-66.7%,PASS",
            "Markdown Doc preview,240 ms,138 ms,-42.5%,PASS",
            "Sheet CSV render,195 ms,112 ms,-42.6%,PASS",
            "Kitty thumb (=s800),610 ms,145 ms,-76.2%,PASS",
            "Resumable upload (25MB),3.4 s,2.1 s,-38.2%,PASS",
            "Peak RSS memory,31.2 MB,22.4 MB,-28.2%,PASS",
            "Idle CPU usage,0.4%,0.1%,-75.0%,PASS",
            "OSC 8 overlay pass,0.9 ms,0.4 ms,-55.6%,PASS",
            "Latte theme remap,1.4 ms,0.7 ms,-50.0%,PASS",
        ]
    )
    (blob_dir / blob_filename("xls_bench", ts_sheet, "text")).write_text(csv_text)

    doc_md = """# Q4 Release Plan — dash-suite v0.2

Owner: Maya Lin · Updated Dec 24, 2026

## Highlights
- Unified Google OAuth 2.0 store (`dash-auth`) shared by `gmail-dash` & `drive-dash`
- 2-column Yazi-inspired Google Drive browser (`Current | Preview`, toggle 3-col with `z`)
- Instant Kitty inline previews for images, PDFs, and Google Slides thumbnails
- Background transfer queue (`w`) for resumable uploads & recursive folder downloads

## Launch Checklist
- [x] Extract `dash-auth` with atomic `0600` token writes & incremental scopes
- [x] Verify stale-while-revalidate metadata + 200 MB LRU blob cache
- [x] Add `$EDITOR` edit-and-sync-back with `modifiedTime` conflict check
- [x] Verify Sharing & Permissions modal (add, cycle role, link toggle)
- [ ] Cut `v0.2.0` release tag and publish binaries

## CLI Quickstart
```sh
drive-dash --account work
drive-dash --open https://drive.google.com/drive/folders/fld_eng
```
"""
    (blob_dir / blob_filename("doc_plan", ts_doc, "text")).write_text(doc_md)

    checklist_md = """# Release Checklist
- [x] `cargo fmt --check`
- [x] `cargo clippy --all-targets -- -D warnings`
- [x] `cargo test` (160 passed)
- [x] Capture synthetic demo screenshots
"""
    (blob_dir / blob_filename("md_check", ts_md, "text")).write_text(checklist_md)
    (blob_dir / blob_filename("md_cjk", ts_md, "text")).write_text(
        "# 2026 Q4 季度路线图\n\n- 完成 `drive-dash` 两栏极速浏览\n- 共享 Google OAuth 凭据 (`dash-auth`)\n- 支持 Kitty 内联图片预览与 OSC 8 超链接\n"
    )
    (blob_dir / blob_filename("rs_sync", ts_rs, "text")).write_text(
        "// Incremental Drive sync helper\npub async fn refresh_folder(id: &str) -> anyhow::Result<usize> {\n    Ok(id.len())\n}\n"
    )

    png_bytes = make_synthetic_diagram_png(760, 480)
    (blob_dir / blob_filename("img_arch", ts_img, "png")).write_bytes(png_bytes)


if __name__ == "__main__":
    main()
