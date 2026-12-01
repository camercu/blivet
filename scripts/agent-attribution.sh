#!/bin/sh
# Rejects agent attribution trailers: the exact ones Claude Code writes, each
# anchored to the start of a line. Prose that mentions them is not
# attribution. Nor is a co-author named Claude outside anthropic.com. One at
# anthropic.com is taken for the agent, since its display name varies by
# model ("Claude Opus 4.1").
#
#   agent-attribution.sh message <file>  check one commit message (commit-msg)
#   agent-attribution.sh history         check every commit reachable from HEAD
#
# `history` runs on every push, not only on PRs: the trailers that reached
# the v0.14.0 release notes came in by direct push to main, where the
# commit-msg hook had not run. It exempts no author, Dependabot included: an
# amended or squashed Dependabot commit keeps its sign-off and can gain a
# trailer. A commit that matches but is not attribution can be accepted
# without rewriting history: add its full SHA and a reason to
# scripts/agent-attribution-allowlist.txt.
set -eu

pattern='^(?:Claude-Session: https?://claude\.(?:ai|com)/|Co-Authored-By:\s+Claude\b[^<\n]*<[^>\n]*@anthropic\.com>|(?:\x{1F916} )?Generated with \[Claude Code\]\()'

# Reads a message on stdin; exits 0 when it carries a trailer.
matches() {
    PATTERN=$pattern perl -CSD -0777 -ne 'exit(/$ENV{PATTERN}/im ? 0 : 1)'
}

case ${1:-} in
message)
    file=${2:?usage: agent-attribution.sh message <file>}
    if matches <"$file"; then
        echo "agent attribution trailers (Claude-Session:, a Claude co-author, Generated with Claude Code) are not allowed" >&2
        exit 1
    fi
    ;;
history)
    # A shallow clone would scan a handful of commits and pass having proven
    # nothing.
    if [ "$(git rev-parse --is-shallow-repository)" = true ]; then
        echo "the clone is shallow; fetch full history (fetch-depth: 0) before scanning" >&2
        exit 1
    fi
    allowlist="$(dirname "$0")/agent-attribution-allowlist.txt"
    allowed=$(sed -e 's/#.*//' "$allowlist" | awk 'NF { print $1 }')
    offenders=0
    scanned=0
    for sha in $(git rev-list HEAD); do
        scanned=$((scanned + 1))
        if printf '%s\n' "$allowed" | grep -qx "$sha"; then continue; fi
        if git log -1 --format=%B "$sha" | matches; then
            [ "$offenders" -eq 0 ] && echo "commits that carry an agent attribution trailer:" >&2
            echo "  $(git log -1 --format='%H %s' "$sha")" >&2
            offenders=$((offenders + 1))
        fi
    done
    # Every commit git counts must have been read.
    expected=$(git rev-list --count HEAD)
    if [ "$scanned" -ne "$expected" ]; then
        echo "scanned $scanned commits but HEAD has $expected; not trusting a partial scan" >&2
        exit 1
    fi
    if [ "$offenders" -gt 0 ]; then exit 1; fi
    echo "no agent attribution trailers in $scanned commits"
    ;;
*)
    echo "usage: agent-attribution.sh message <file> | history" >&2
    exit 2
    ;;
esac
