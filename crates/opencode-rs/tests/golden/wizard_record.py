#!/usr/bin/env python3
"""Records `wizard.json` goldens from the reference implementation and
self-checks them against this port's binary.

Reference: the installed upstream `opencode` binary (2.4.6; override with
$OPENCODE_BIN), driven in a tmux PTY (real terminal replies to queries),
raw pane output captured with `tmux pipe-pane`.
Port binary: $PORT_BIN (default: ../../../../target/debug/opencode-rs relative to
the workspace, or $CARGO_TARGET_DIR/debug/opencode-rs).

Per case both binaries are driven with identical key chunks (segmented by
output quiescence) and the captures compared. The golden `expected` is the
upstream capture with only mechanical identity normalisations applied:
PTY CRLF -> LF, `opencode v<version>` -> `opencode-rs vVERSION`,
`$ opencode ` -> `$ opencode-rs `, `OpenCode command line interface` ->
`opencode-rs command line interface`. For `run` cases the capture is cut at the
end of the final toggle's submit frame (the executed command's own output
is not part of the transcript, matching the test's ScriptTerminal).
For `failed` cases the capture is split into `expected` (wizard output)
and `end.error` (the upstream error's first line; stack traces are cut).

Usage: wizard_record.py [--write wizard.json]
Without --write it only reports per-case upstream/port comparisons.
"""
import os, re, subprocess, sys, tempfile, time, shutil, json

EXT_TMP = "/Volumes/WD-SN770/codex-cache/opencode-rust/tmp"
UP_BIN = os.environ.get("OPENCODE_BIN", "/opt/homebrew/bin/opencode")
_here = os.path.dirname(os.path.abspath(__file__))
PORT_BIN = os.environ.get(
    "PORT_BIN",
    os.path.join(os.environ.get("CARGO_TARGET_DIR") or os.path.join(_here, "..", "..", "..", "..", "target"), "debug", "opencode-rs"),
)

ENTER = "\r"; DOWN = "\x1b[B"; UP = "\x1b[A"; RIGHT = "\x1b[C"; LEFT = "\x1b[D"
CTRL_C = "\x03"; BS = "\x7f"; ESC = "\x1b"

KEYMAP = {ENTER: "Enter", DOWN: "Down", UP: "Up", RIGHT: "Right", LEFT: "Left",
          CTRL_C: "C-c", BS: "BSpace", ESC: "Escape", "\x1b[5~": "PageUp", "\x1b[6~": "PageDown"}

CASES = [
    # name, args, keys, cols, colors, end-kind
    ("models-run", ["models", "--wizard"], [ENTER], 100, True, "run"),
    ("models-decline", ["models", "--wizard"], [RIGHT, ENTER], 100, True, "declined"),
    ("models-cancel-toggle", ["models", "--wizard"], [CTRL_C], 100, True, "cancelled"),
    ("paths-skip-run", ["debug", "paths", "home", "--wizard"], [ENTER, ENTER], 100, True, "run"),
    ("paths-set-choice", ["debug", "paths", "home", "--wizard"], ["y", DOWN, DOWN, ENTER, ENTER], 100, True, "run"),
    ("paths-cancel-set", ["debug", "paths", "home", "--wizard"], [CTRL_C], 100, True, "cancelled"),
    ("paths-cancel-choice", ["debug", "paths", "home", "--wizard"], ["y", CTRL_C], 100, True, "cancelled"),
    ("paths-narrow", ["debug", "paths", "home", "--wizard"], [ENTER, ENTER], 40, True, "run"),
    ("paths-nocolor", ["debug", "paths", "home", "--wizard"], [ENTER, ENTER], 100, False, "run"),
    ("paths-noarg-skip-run", ["debug", "paths", "--wizard"], [ENTER, ENTER], 100, True, "run"),
    ("auth-list-format-json", ["auth", "list", "--wizard"], ["y", DOWN, ENTER, ENTER], 100, True, "run"),
    ("auth-list-format-default", ["auth", "list", "--wizard"], ["y", ENTER, ENTER], 100, True, "run"),
    ("stats-skip-decline", ["stats", "--wizard"], [ENTER] * 10 + [RIGHT, ENTER], 100, True, "declined"),
    ("stats-set-days-decline", ["stats", "--wizard"], ["y", "30", ENTER] + [ENTER] * 9 + [RIGHT, ENTER], 100, True, "declined"),
    ("stats-set-limit-decline", ["stats", "--wizard"], [ENTER] * 8 + ["y", "9", ENTER, ENTER, RIGHT, ENTER], 100, True, "declined"),
    ("api-decline", ["api", "--wizard"], [ENTER, ENTER, ENTER, ENTER, "GET /api/info", ENTER, RIGHT, ENTER], 100, True, "declined"),
    ("serve-skip-decline", ["serve", "--wizard"], [ENTER] * 5 + [RIGHT, ENTER], 100, True, "declined"),
    ("models-run-trailing-junk", ["models", "--wizard"], [ENTER, "junk"], 100, True, "run"),
    ("paths-cancel-run-toggle", ["debug", "paths", "home", "--wizard"], [ENTER, CTRL_C], 100, True, "cancelled"),
    ("models-narrow40-run", ["models", "--wizard"], [ENTER], 40, True, "run"),
    ("stats-skip-run", ["stats", "--wizard"], [ENTER] * 11, 100, True, "run"),
    ("auth-list-cancel-format", ["auth", "list", "--wizard"], ["y", CTRL_C], 100, True, "cancelled"),
    ("machine-add-bad-url-failed", ["machine", "add", "--wizard"], ["y", "not a url", ENTER], 100, True, "failed"),
    ("root-select-cancel", ["--wizard"], [CTRL_C], 100, True, "cancelled"),
    ("root-select-upgrade-decline", ["--wizard"], [ENTER, ENTER, ENTER, RIGHT, ENTER], 100, True, "declined"),
    ("upgrade-skip-decline", ["upgrade", "--wizard"], [ENTER, ENTER, RIGHT, ENTER], 100, True, "declined"),
    ("upgrade-set-method-decline", ["upgrade", "--wizard"], ["y", ENTER, ENTER, RIGHT, ENTER], 100, True, "declined"),
    ("upgrade-set-target-decline", ["upgrade", "--wizard"], [ENTER, "y", "1.2.3", ENTER, RIGHT, ENTER], 100, True, "declined"),
    ("upgrade-cancel-method", ["upgrade", "--wizard"], [CTRL_C], 100, True, "cancelled"),
]

CONSUMER = """import os,sys
while True:
    b=os.read(0,65536)
    if not b: break
    os.write(1,b)
"""


def record(binpath, args, keys, cols, colors, endkind):
    base = tempfile.mkdtemp(prefix="wizrec-", dir=EXT_TMP)
    home, work = base + "/home", base + "/work"
    os.makedirs(work, exist_ok=True)
    for s in ["config", "data", "state", "cache"]:
        os.makedirs(home + "/" + s, exist_ok=True)
    cap = base + "/raw.bin"; open(cap, "wb").close()
    consumer = base + "/consumer.py"; open(consumer, "w").write(CONSUMER)
    sess = "wizrec"
    subprocess.run(["tmux", "kill-session", "-t", sess], capture_output=True)
    env = (f'HOME={home} XDG_CONFIG_HOME={home}/config XDG_DATA_HOME={home}/data '
           f'XDG_STATE_HOME={home}/state XDG_CACHE_HOME={home}/cache TERM=xterm-256color '
           f'OPENCODE_DISABLE_MODELS_FETCH=1 ' + ("" if colors else "NO_COLOR=1 ") +
           f'sh -c \'exec "$0" {" ".join(args)}\' "{binpath}"')
    subprocess.run(["tmux", "new-session", "-d", "-s", sess, "-x", str(cols), "-y", "30",
                    "-c", work, env], check=True)
    subprocess.run(["tmux", "pipe-pane", "-t", sess, "-o", f"python3 -u {consumer} >> {cap}"], check=True)

    def size():
        return os.path.getsize(cap)

    def quiesce(stable_ms, cap_s=10):
        last, stable, waited = size(), 0, 0
        while stable < stable_ms and waited < cap_s * 1000:
            time.sleep(0.05); waited += 50
            s = size()
            if s == last: stable += 50
            else: stable, last = 0, s

    def alive():
        return subprocess.run(["tmux", "has-session", "-t", sess], capture_output=True).returncode == 0

    quiesce(700)
    for k in keys:
        if not alive():
            break
        if k in KEYMAP:
            subprocess.run(["tmux", "send-keys", "-t", sess, KEYMAP[k]])
        else:
            subprocess.run(["tmux", "send-keys", "-t", sess, "-l", k])
        quiesce(350)
    if endkind in ("declined", "cancelled", "failed"):
        deadline = time.time() + 12
        while alive() and time.time() < deadline:
            time.sleep(0.25)
    data = open(cap, "rb").read()
    subprocess.run(["tmux", "kill-session", "-t", sess], capture_output=True)
    time.sleep(0.3)
    shutil.rmtree(base, ignore_errors=True)
    return data


def normalize(data: bytes, upstream: bool) -> str:
    text = data.decode("utf-8", "replace").replace("\r\n", "\n")
    if upstream:
        text = text.replace("opencode\x1b[0m \x1b[37mv2.4.6\x1b[0m", "opencode-rs\x1b[0m \x1b[37mvVERSION\x1b[0m")
        text = text.replace("opencode v2.4.6", "opencode-rs vVERSION")
        text = text.replace("OpenCode command line interface", "opencode-rs command line interface")
        text = text.replace("$ opencode ", "$ opencode-rs ")
        # Bare command line (`$ opencode` + ANSI, root-select cases).
        text = text.replace("$ opencode\x1b", "$ opencode-rs\x1b")
    else:
        text = re.sub(r"opencode-rs\x1b\[0m \x1b\[37mv[^\x1b]+", "opencode-rs\x1b[0m \x1b[37mvVERSION", text)
        text = re.sub(r"opencode-rs v[^\s\x1b]+", "opencode-rs vVERSION", text)
    return text


def cut_run(text: str) -> str:
    idx = text.rfind("Run this command?")
    if idx < 0:
        return text
    show = text.find("\x1b[?25h", idx)
    if show < 0:
        return text
    end = show + len("\x1b[?25h")
    if text[end:end + 1] == "\n":
        end += 1
    return text[:end]


def process(data: bytes, upstream: bool, endkind: str):
    text = normalize(data, upstream)
    if endkind == "run":
        return cut_run(text), None
    if endkind == "failed":
        # split at the Effect CLI error line; stack traces after its first line are cut
        idx = text.find("~effect/cli/CliError/")
        if idx >= 0:
            line_end = text.find("\n", idx)
            return text[:idx], text[idx:line_end if line_end >= 0 else len(text)]
    return text, None


def main():
    write_path = None
    if "--write" in sys.argv:
        write_path = sys.argv[sys.argv.index("--write") + 1]
    goldens = []
    only = sys.argv[1] if len(sys.argv) > 1 and not sys.argv[1].startswith("--") else None
    for name, args, keys, cols, colors, endkind in CASES:
        if only and only not in name:
            continue
        if name in os.environ.get("WIZ_SKIP", "").split(","):
            continue
        up_raw = record(UP_BIN, args, keys, cols, colors, endkind)
        port_raw = record(PORT_BIN, args, keys, cols, colors, endkind)
        up_text, up_err = process(up_raw, True, endkind)
        port_text, port_err = process(port_raw, False, endkind)
        same = up_text == port_text and up_err == port_err
        print(f"{'PASS' if same else 'DIFF'} {name} end={endkind} up_bytes={len(up_raw)} port_bytes={len(port_raw)}")
        if not same:
            a, b = up_text, port_text
            i = next((j for j in range(min(len(a), len(b))) if a[j] != b[j]), min(len(a), len(b)))
            print(f"  first diff at {i}:")
            print(f"  UP  ..{a[max(0,i-60):i+120]!r}")
            print(f"  PORT..{b[max(0,i-60):i+120]!r}")
            if up_err != port_err:
                print(f"  err UP={up_err!r} PORT={port_err!r}")
        end = {"kind": endkind}
        if endkind == "failed" and up_err:
            end["error"] = up_err
        goldens.append({
            "name": name, "args": args, "keys": keys, "columns": cols,
            "colors": colors, "end": end, "expected": up_text,
        })
    if write_path:
        with open(write_path, "w") as f:
            json.dump(goldens, f, ensure_ascii=False, indent=1)
        print(f"wrote {len(goldens)} cases to {write_path}")


if __name__ == "__main__":
    main()
