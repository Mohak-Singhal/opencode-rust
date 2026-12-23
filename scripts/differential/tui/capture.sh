#!/usr/bin/env bash
# Capture one fixed-size TUI screen for comparison with upstream v2.6.7.
# usage: capture.sh <label> <binary> <outfile> [keys...]
# env:   SETTLE=seconds (default 15), WIDTH/HEIGHT (100x30)
#        ATTRS=1 captures ANSI attributes; BINARGS supplies extra binary args.
#        TMPDIR or TUI_CAPTURE_ROOT selects isolated storage. The root must not
#        exist already, so the script never removes another capture or user data.
set -euo pipefail
LABEL=$1
BIN=$2
OUT=$3
shift 3
case "$BIN" in
  /*) ;;
  */*) BIN="$PWD/${BIN#./}" ;;
  *) BIN="$(command -v "$BIN")" ;;
esac
ROOT=${TUI_CAPTURE_ROOT:-${TMPDIR:-/tmp}/tui-cmp-$LABEL}
if [[ -e "$ROOT" ]]; then
  echo "capture root already exists: $ROOT" >&2
  exit 2
fi
mkdir -p "$ROOT/home" "$ROOT/work" "$(dirname "$OUT")"
(cd "$ROOT/work" && git init -q .)
SESS="tuicmp-$LABEL"
read -r -a BIN_EXTRA <<< "${BINARGS:-}"
cleanup() {
  tmux kill-session -t "$SESS" >/dev/null 2>&1 || true
  env HOME="$ROOT/home" \
    XDG_DATA_HOME="$ROOT/home/.local/share" \
    XDG_CONFIG_HOME="$ROOT/home/.config" \
    XDG_CACHE_HOME="$ROOT/home/.cache" \
    XDG_STATE_HOME="$ROOT/home/.local/state" \
    "$BIN" service stop >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM
tmux new-session -d -s "$SESS" -x "${WIDTH:-100}" -y "${HEIGHT:-30}" -c "$ROOT/work" \
  env HOME="$ROOT/home" XDG_DATA_HOME="$ROOT/home/.local/share" XDG_CONFIG_HOME="$ROOT/home/.config" \
      XDG_CACHE_HOME="$ROOT/home/.cache" XDG_STATE_HOME="$ROOT/home/.local/state" \
      TERM=xterm-256color OPENCODE_DISABLE_AUTOUPDATE=1 "$BIN" "${BIN_EXTRA[@]}"
sleep "${SETTLE:-15}"
for key in "$@"; do
  tmux send-keys -t "$SESS" "$key"
  sleep 2
done
if [[ -n "${ATTRS:-}" ]]; then
  tmux capture-pane -e -t "$SESS" -p > "$OUT"
else
  tmux capture-pane -t "$SESS" -p > "$OUT"
fi
if [[ ! -s "$OUT" ]]; then
  echo "captured screen is empty: $OUT" >&2
  exit 1
fi
printf 'captured %s -> %s (%s lines)\n' "$LABEL" "$OUT" "$(wc -l < "$OUT")"
