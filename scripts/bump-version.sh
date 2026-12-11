#!/usr/bin/env bash
# Bump VKing's single-source-of-truth workspace version in Cargo.toml and refresh Cargo.lock.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ $# -ne 1 ]]; then
    echo "Usage: $0 <X.Y.Z>" >&2
    exit 2
fi

NEW_VERSION="${1#v}"
if [[ ! "${NEW_VERSION}" =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][0-9A-Za-z.-]+)?$ ]]; then
    echo "error: invalid semantic version '${1}' (expected e.g. 0.2.1)" >&2
    exit 2
fi

cd "${SCRIPT_DIR}"

python3 - "${NEW_VERSION}" <<'PY'
import re, sys
from pathlib import Path

new_ver = sys.argv[1]
p = Path("Cargo.toml")
text = p.read_text()

pattern = re.compile(
    r'(\[workspace\.package\][^\[]*?version\s*=\s*")([^"]+)(")',
    re.DOTALL,
)
match = pattern.search(text)
if not match:
    sys.exit("error: could not find [workspace.package] version in Cargo.toml")

old_ver = match.group(2)
updated = pattern.sub(rf'\g<1>{new_ver}\g<3>', text, count=1)
p.write_text(updated)
print(f"Bumped VKing version: {old_ver} -> {new_ver}")
PY

cargo metadata --format-version 1 >/dev/null
echo "Updated Cargo.toml and Cargo.lock (exposed as vmui_core::APP_VERSION)."
