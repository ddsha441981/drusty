#!/usr/bin/env bash
# Link check (T-007): every relative Markdown link in repo docs resolves.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

files=("README.md" "CHANGELOG.md" "LICENSE" "ENGINEERING.md" "AGENTS.md" "MEMORY.md" "DECISIONS.md" "WORKFLOWS.md")
while IFS= read -r -d '' f; do files+=("$f"); done < <(find agents backlog ci references skills-mcp standards crates -name '*.md' -print0 2>/dev/null)

fail=0
checked=0
for f in "${files[@]}"; do
    [ -f "$f" ] || continue
    dir="$(dirname "$f")"
    while IFS= read -r link; do
        [ -z "$link" ] && continue
        case "$link" in
            http://*|https://*|mailto:*|\#*) continue ;;
        esac
        target="${link%%#*}"
        [ -z "$target" ] && continue
        checked=$((checked + 1))
        if [ ! -e "$dir/$target" ]; then
            echo "BROKEN: $f -> $link"
            fail=1
        fi
    done < <(grep -oE '\]\([^)]+\)' "$f" | sed -E 's/^\]\(//; s/\)$//' | sed -E 's/ .*$//')
done

if [ "$fail" -ne 0 ]; then
    echo "link check: FAILED"
    exit 1
fi
echo "link check: OK ($checked relative links)"
