#!/bin/sh
# Repository commit policy; POSIX sh, no external dependencies beyond git/grep.
set -eu
usage() { echo 'usage: check-commit-policy.sh --staged | --message "subject"' >&2; exit 2; }
[ "$#" -ge 1 ] || usage
case "$1" in
  --message)
    [ "$#" -eq 2 ] || usage
    subject=$(printf '%s\n' "$2" | sed -n '1p')
    [ -n "$subject" ] || { echo 'Commit subject must not be empty' >&2; exit 1; }
    if printf '%s\n' "$subject" | grep -Eiq '(^|[[:space:]_/-])(phase[[:space:]_-]*[0-9]+|p[0-9]{2,}|wave[[:space:]_-]*[0-9]+)([[:space:]_/-]|$)'; then
      echo 'Commit subjects must describe outcomes, not phases or waves' >&2; exit 1
    fi
    if printf '%s\n' "$subject" | grep -Eiq '^(docs|chore|fix|feat|test|style|refactor|perf|build|ci|revert)(\([^)]*\))?!?:[[:space:]]*'; then
      echo 'Conventional-commit prefixes are not allowed; use an outcome-based subject' >&2; exit 1
    fi
    ;;
  --staged)
    [ "$#" -eq 1 ] || usage
    staged=$(git diff --cached --name-only --diff-filter=ACMR)
    [ -n "$staged" ] || { echo 'No staged files' >&2; exit 1; }
    if ! printf '%s\n' "$staged" | grep -Ev '(^docs/|\.md$|\.mdx$|\.rst$|\.txt$)' >/dev/null; then
      echo 'Documentation-only commits are not allowed; group docs with verified implementation or tests' >&2
      exit 1
    fi
    ;;
  *) usage ;;
esac
