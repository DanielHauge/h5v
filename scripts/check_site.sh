#!/usr/bin/env bash
# GNU/Linux x86_64: build with pinned Oranda and stage /h5v links.
# Internal link validation is a separate step: run hyperlink 0.1.29 LINK_ROOT,
# or call .github/workflows/web.yml for both steps (no publication).
# Usage: bash scripts/check_site.sh LINK_ROOT (a fresh staging directory).
set -euo pipefail
if (( $# != 1 )); then
    echo "Usage: bash scripts/check_site.sh LINK_ROOT" >&2
    exit 2
fi
link_root="$(mkdir -p "$1" && cd "$1" && pwd)"
if [[ -e "$link_root/h5v" ]]; then
    echo "Refusing to overwrite existing link staging: $link_root/h5v" >&2
    exit 1
fi
cd "$(dirname "${BASH_SOURCE[0]}")/.."

tools="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/h5v-site-tools.XXXXXX")"
trap 'rm -rf "$tools"' EXIT
archive="oranda-x86_64-unknown-linux-gnu.tar.gz"
release="https://github.com/axodotdev/oranda/releases/download/v0.6.5"
for file in "$archive" "$archive.sha256"; do
    curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
        --connect-timeout 15 --max-time 120 \
        "$release/$file" --output "$tools/$file"
done
(cd "$tools" && sha256sum --check "$archive.sha256")
tar -xzf "$tools/$archive" -C "$tools"
version="$("$tools/oranda-x86_64-unknown-linux-gnu/oranda" --version)"
echo "$version"
[[ "$version" == "oranda 0.6.5" ]]
timeout --signal=TERM --kill-after=10s 300s \
    "$tools/oranda-x86_64-unknown-linux-gnu/oranda" build
touch public/.nojekyll
test -s public/favicon.ico
grep -Fq '/h5v/favicon.ico' public/index.html
cp -R public "$link_root/h5v"
echo "Site staged for internal link checking at $link_root"
