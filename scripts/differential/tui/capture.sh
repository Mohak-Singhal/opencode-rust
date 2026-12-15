#!/bin/zsh
# Capture one TUI screen (upstream opencode 2.4.6 vs this port) at fixed size
# with isolated homes, for text-grid comparison. Terminal cell text is the
# render surface, so tmux capture-pane text is the comparison artifact
# (colors/attributes are not compared).
#
# usage: capture.sh <label> <binary> <outfile> [keys...]
# env:   SETTLE=seconds to wait before capture (default 15)
#        WIDTH/HEIGHT=terminal size (default 100x30)
#        ATTRS=1 to capture with escape sequences (capture-pane -e)
#        BINARGS=extra args for the binary (port captures use --standalone:
#                the managed background-service port can collide with a
#                running upstream service on a dev machine, and the TUI
#                then waits on "Starting background server...")
set -u
LABEL=$1; BIN=$2; OUT=$3; shift 3
# The tmux session runs in the temp worktree, so a relative binary path would not resolve.
case "$BIN" in
  /*) ;;
  */*) BIN="$PWD/${BIN#./}" ;;
  *) BIN="$(command -v "$BIN")" ;;
esac
ROOT=/tmp/tui-cmp-$LABEL
rm -rf "$ROOT"; mkdir -p "$ROOT/home" "$ROOT/work"
(cd "$ROOT/work" && git init -q .)
SESS="tuicmp-$LABEL"
tmux kill-session -t "$SESS" 2>/dev/null
tmux new-session -d -s "$SESS" -x ${WIDTH:-100} -y ${HEIGHT:-30} -c "$ROOT/work" \
  env HOME="$ROOT/home" XDG_DATA_HOME="$ROOT/home/.local/share" XDG_CONFIG_HOME="$ROOT/home/.config" \
      XDG_CACHE_HOME="$ROOT/home/.cache" XDG_STATE_HOME="$ROOT/home/.local/state" \
      TERM=xterm-256color OPENCODE_DISABLE_AUTOUPDATE=1 "$BIN" ${BINARGS:-}
sleep ${SETTLE:-15}
for k in "$@"; do tmux send-keys -t "$SESS" "$k"; sleep 2; done
if [[ -n "${ATTRS:-}" ]]; then
  tmux capture-pane -e -t "$SESS" -p > "$OUT"
else
  tmux capture-pane -t "$SESS" -p > "$OUT"
fi
tmux kill-session -t "$SESS" 2>/dev/null
echo "captured $LABEL -> $OUT ($(wc -l < "$OUT") lines)"
