#!/usr/bin/env bash
# Compares the tools pinned in .github/versions.env with their newest releases
# and lists the ones that are behind. Changes nothing. Exits 1 if any is
# behind, 2 if a lookup failed.
#
# A release counts once it is a week old, as in .github/dependabot.yml, so a
# broken or compromised one has time to be noticed first. WiX is only compared
# within version 5; versions.env says why.
#
# Usage: packaging/check-tool-versions.sh
set -euo pipefail
cd "$(dirname "$0")/.."
. .github/versions.env

api() { curl -sSfL --max-time 30 -A tool-version-check "$@"; }

# The newest release that is not a pre-release and is a week old, without a
# leading "v".
github() {
    api "https://api.github.com/repos/$1/releases?per_page=30" |
        jq -r '[.[] | select(.prerelease or .draft | not)
                | select((.published_at | fromdate) < now - 7 * 86400) | .tag_name
                | select(test("^v?[0-9]"))][0] // empty | ltrimstr("v")'
}
crate() {
    api "https://crates.io/api/v1/crates/$1" |
        jq -r '[.versions[] | select(.yanked or (.num | contains("-")) | not)
                | select((.created_at | sub("\\..*"; "Z") | fromdate) < now - 7 * 86400) | .num][0] // empty'
}
nuget() { # name, major version
    api "https://api.nuget.org/v3-flatcontainer/$1/index.json" |
        jq -r '[.versions[] | select(contains("-") | not)
                | select(startswith("'"$2"'."))][-1] // empty'
}

status=0
check() { # name, pinned, newest
    if [[ -z "$3" || "$3" == null ]]; then
        echo "?  $1 $2: no release found"
        status=2
    elif [[ "$2" == "$3" ]]; then
        echo "=  $1 $2"
    else
        echo ">  $1 $2: $3 is out"
        [[ $status == 2 ]] || status=1
    fi
}

check trunk "$TRUNK_VERSION" "$(github trunk-rs/trunk || true)"
check cargo-deb "$CARGO_DEB_VERSION" "$(crate cargo-deb || true)"
check wix "$WIX_VERSION" "$(nuget wix 5 || true)"
check appimagetool "$APPIMAGETOOL_VERSION" "$(github AppImage/appimagetool || true)"
check type2-runtime "$APPIMAGE_RUNTIME_VERSION" "$(github AppImage/type2-runtime || true)"
exit $status
