#!/bin/sh
# What scripts/agent-attribution.sh must catch and must let through. Run by
# `just check-attribution`.
set -eu
script="$(dirname "$0")/agent-attribution.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failures=0

# check <want: reject|accept> <crlf: 0|1> <line>
check() {
    printf 'fix: a thing\n\nWhy it changed.\n\n%s\n' "$3" >"$work/msg"
    if [ "$2" = 1 ]; then perl -pi -e 's/\n/\r\n/' "$work/msg"; fi
    if sh "$script" message "$work/msg" 2>/dev/null; then got=accept; else got=reject; fi
    if [ "$got" != "$1" ]; then
        echo "FAIL want $1 (crlf=$2): $3" >&2
        failures=$((failures + 1))
    fi
}

for t in \
    'Claude-Session: https://claude.ai/code/session_012JnkN8FDY3vPk5b3CrPiKA' \
    'Claude-Session: https://claude.com/code/session_x' \
    'Claude-Session: http://claude.ai/code/session_x' \
    'Co-Authored-By: Claude <noreply@anthropic.com>' \
    'Co-Authored-By: Claude Opus 4.1 <noreply@anthropic.com>' \
    'co-authored-by:  Claude <claude@anthropic.com>' \
    '🤖 Generated with [Claude Code](https://claude.com/claude-code)' \
    'Generated with [Claude Code](https://claude.ai/code)'; do
    check reject 0 "$t"
    check reject 1 "$t"
done

for t in \
    'Drop the "Generated with Claude" footer from the notes.' \
    'Drop the Generated with [Claude Code] footer from the notes.' \
    '- Generated with [Claude Code] is what the old footer said.' \
    'Note: Generated with [Claude Code] lines are rejected.' \
    'Generated with [Claude Code] was the footer, without a link.' \
    'Old notes end in 🤖 Generated with [Claude Code](https://claude.com/claude-code).' \
    'Co-authored-by: Claude Shannon <claude@example.com>' \
    'Claude-Session: wrapping onto a new line in prose' \
    'See Claude-Session: https://claude.ai/code/x in the notes.' \
    'Strip Co-Authored-By: Claude <noreply@anthropic.com> from the notes.' \
    'Co-Authored-By: Claudette <claudette@anthropic.com>' \
    'Signed-off-by: dependabot[bot] <support@github.com>'; do
    check accept 0 "$t"
done

if [ "$failures" -gt 0 ]; then
    echo "$failures attribution case(s) failed" >&2
    exit 1
fi
echo "attribution cases pass"
