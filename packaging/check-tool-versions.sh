#!/usr/bin/env bash
# Compares the tools pinned in .github/versions.env with their newest releases
# and lists the ones that are behind. Changes nothing. Exits 1 if any is
# behind, 2 if a lookup failed.
#
# Usage: packaging/check-tool-versions.sh
set -euo pipefail
cd "$(dirname "$0")/.."
. .github/versions.env

api() { curl -sSfL --max-time 30 -A tool-version-check "$@"; }

# The newest release that is not a pre-release, without a leading "v".
github() {
    api "https://api.github.com/repos/$1/releases?per_page=30" |
        jq -r '[.[] | select(.prerelease or .draft | not) | .tag_name
                | select(test("^v?[0-9]"))][0] // empty | ltrimstr("v")'
}
crate() { api "https://crates.io/api/v1/crates/$1" | jq -r .crate.max_stable_version; }
nuget() {
    api "https://api.nuget.org/v3-flatcontainer/$1/index.json" |
        jq -r '[.versions[] | select(contains("-") | not)][-1]'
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
check wix "$WIX_VERSION" "$(nuget wix || true)"
check appimagetool "$APPIMAGETOOL_VERSION" "$(github AppImage/appimagetool || true)"
check type2-runtime "$APPIMAGE_RUNTIME_VERSION" "$(github AppImage/type2-runtime || true)"
exit $status
