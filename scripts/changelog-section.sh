#!/bin/sh
# Print the body of one version's section of CHANGELOG.md (Keep a Changelog
# format), without its "## [x.y.z]" heading. Fails when the section is
# missing or empty, so a release never goes out without notes.
#
# usage: scripts/changelog-section.sh <version> [changelog]
set -eu

version=${1:?usage: changelog-section.sh <version> [changelog]}
changelog=${2:-CHANGELOG.md}

notes=$(awk -v v="$version" '
    index($0, "## [" v "]") == 1 { found = 1; next }
    found && /^## \[/ { exit }
    found && /^\[[^]]*\]: / { exit }
    found { print }
' "$changelog")

# Drop leading and trailing blank lines.
notes=$(printf '%s\n' "$notes" | awk 'NF { seen = 1 } seen' | awk '{ lines[NR] = $0 } NF { last = NR } END { for (i = 1; i <= last; i++) print lines[i] }')

if [ -z "$notes" ]; then
    echo "changelog-section.sh: no notes for version $version in $changelog" >&2
    exit 1
fi
printf '%s\n' "$notes"
