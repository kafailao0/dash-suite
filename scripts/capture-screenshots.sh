#!/usr/bin/env bash
# Launch gmail-dash, drive-dash, gdocs-dash, cal-dash, or keep-dash against 100% synthetic demo fixtures
# in isolated temporary XDG directories (never touches your real ~/.config, ~/.cache,
# or ~/.local/share).
#
# Usage:
#   ./scripts/capture-screenshots.sh gmail
#   ./scripts/capture-screenshots.sh drive
#   ./scripts/capture-screenshots.sh gdocs
#   ./scripts/capture-screenshots.sh cal
#   ./scripts/capture-screenshots.sh keep
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEMO_DIR="$REPO_ROOT/assets/demo"
MODE="${1:-}"

if [[ "$MODE" != "gmail" && "$MODE" != "drive" && "$MODE" != "gdocs" && "$MODE" != "cal" && "$MODE" != "keep" ]]; then
  echo "Usage: $0 <gmail|drive|gdocs|cal|keep>" >&2
  exit 1
fi

TMP_ROOT="$(mktemp -d -t dash-suite-demo-XXXXXX)"
trap 'rm -rf "$TMP_ROOT"' EXIT

if [[ "$MODE" == "gmail" ]]; then
  mkdir -p "$TMP_ROOT/cache/gmail-dash" "$TMP_ROOT/data/gmail-dash" "$TMP_ROOT/config/gmail-dash"
  cp "$DEMO_DIR/gmail-demo-cache.json" "$TMP_ROOT/cache/gmail-dash/cache.json"
  cp "$DEMO_DIR/gmail-demo-state.json" "$TMP_ROOT/data/gmail-dash/state.json"

  BIN="$REPO_ROOT/target/release/gmail-dash"
  [[ -x "$BIN" ]] || BIN="gmail-dash"

  XDG_CACHE_HOME="$TMP_ROOT/cache" \
  XDG_DATA_HOME="$TMP_ROOT/data" \
  XDG_CONFIG_HOME="$TMP_ROOT/config" \
    "$BIN" --offline
elif [[ "$MODE" == "drive" ]]; then
  python3 "$DEMO_DIR/drive-demo-setup.py" "$TMP_ROOT"

  BIN="$REPO_ROOT/target/release/drive-dash"
  [[ -x "$BIN" ]] || BIN="drive-dash"

  XDG_CACHE_HOME="$TMP_ROOT/cache" \
  XDG_DATA_HOME="$TMP_ROOT/data" \
  XDG_CONFIG_HOME="$TMP_ROOT/config" \
    "$BIN" --offline
elif [[ "$MODE" == "gdocs" ]]; then
  python3 "$DEMO_DIR/gdocs-demo-setup.py" "$TMP_ROOT"

  BIN="$REPO_ROOT/target/release/gdocs-dash"
  [[ -x "$BIN" ]] || BIN="gdocs-dash"

  shift || true
  XDG_CACHE_HOME="$TMP_ROOT/cache" \
  XDG_DATA_HOME="$TMP_ROOT/data" \
  XDG_CONFIG_HOME="$TMP_ROOT/config" \
    "$BIN" --offline "$@"
elif [[ "$MODE" == "cal" ]]; then
  python3 "$DEMO_DIR/cal-demo-setup.py" "$TMP_ROOT"

  BIN="$REPO_ROOT/target/release/cal-dash"
  [[ -x "$BIN" ]] || BIN="cal-dash"

  shift || true
  XDG_CACHE_HOME="$TMP_ROOT/cache" \
  XDG_DATA_HOME="$TMP_ROOT/data" \
  XDG_CONFIG_HOME="$TMP_ROOT/config" \
    "$BIN" --offline "$@"
else
  mkdir -p "$TMP_ROOT/data/keep-dash"
  cp "$DEMO_DIR/keep-demo-state.json" "$TMP_ROOT/data/keep-dash/state.json"
  cat >"$TMP_ROOT/config.toml" <<EOF
[cli]
command = ["python3", "$DEMO_DIR/keep-demo-adapter.py"]
batch_args = []

[cli.env]
KEEP_DEMO_TMP = "$TMP_ROOT/notes-session.json"
EOF

  BIN="$REPO_ROOT/target/release/keep-dash"
  [[ -x "$BIN" ]] || BIN="keep-dash"

  XDG_DATA_HOME="$TMP_ROOT/data" \
    "$BIN" --config "$TMP_ROOT/config.toml"
fi
