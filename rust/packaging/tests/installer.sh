#!/usr/bin/env bash
set -Eeuo pipefail

packaging=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
project=$(cd -- "$packaging/../.." && pwd -P)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/snug-installer-tests.XXXXXX")
trap 'rm -rf -- "$scratch"' EXIT

case "$(uname -s):$(uname -m)" in
  Darwin:arm64) target=aarch64-apple-darwin ;;
  Darwin:x86_64) target=x86_64-apple-darwin ;;
  Linux:aarch64|Linux:arm64) target=aarch64-unknown-linux-gnu ;;
  Linux:x86_64) target=x86_64-unknown-linux-gnu ;;
  *) printf 'Unsupported test host\n' >&2; exit 1 ;;
esac
release_name=snug-1.2.3-$target
release_url=https://github.com/yklucz/snug/releases/download/v1.2.3/$release_name
export MOCK_RELEASE="$scratch/mock-release"
export MOCK_LOG="$scratch/network.log"
mkdir -- "$MOCK_RELEASE" "$scratch/tools"
rustc --edition=2024 -C strip=symbols "$packaging/tests/support/fixture.rs" -o "$MOCK_RELEASE/snug"

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum < "$1"; }
else
  sha256() { shasum -a 256 < "$1"; }
fi
make_release() {
  local hash size
  hash=$(sha256 "$MOCK_RELEASE/snug")
  size=$(wc -c < "$MOCK_RELEASE/snug" | tr -d '[:space:]')
  jq -n --arg name "$release_name" --arg url "$release_url" --arg digest "sha256:${hash%% *}" \
    --argjson size "$size" '{tag_name: "v1.2.3", draft: false, prerelease: false, assets: [{name: $name, browser_download_url: $url, state: "uploaded", digest: $digest, size: $size}]}' \
    > "$MOCK_RELEASE/metadata.json"
}
make_release

cat > "$scratch/tools/curl" <<'MOCK'
#!/usr/bin/env bash
set -eu
output=
url=
while [[ $# -gt 0 ]]; do
  case "$1" in
    --output) output=$2; shift 2 ;;
    https://*) url=$1; shift ;;
    *) shift ;;
  esac
done
printf '%s\n' "$url" >> "$MOCK_LOG"
case "$url" in
  https://api.github.com/repos/yklucz/snug/releases/latest)
    cp -- "$MOCK_RELEASE/metadata.json" "$output"
    printf '200\n' ;;
  https://github.com/yklucz/snug/releases/download/v1.2.3/snug-1.2.3-*)
    touch -- "$output"
    printf '302\n%s' "${MOCK_REDIRECT:-https://release-assets.githubusercontent.com/snug-fixture}" ;;
  https://release-assets.githubusercontent.com/snug-fixture)
    cp -- "$MOCK_RELEASE/snug" "$output"
    printf '200\n' ;;
  *) exit 99 ;;
esac
MOCK
chmod 755 "$scratch/tools/curl"
export PATH="$scratch/tools:$PATH"

install_into() { SNUG_PREFIX="$1" /bin/bash "$project/install.sh"; }
expect_failure() {
  local expected=$1 prefix=$2
  if install_into "$prefix" > "$scratch/failed.stdout" 2> "$scratch/failed.stderr"; then
    printf 'Expected the installer to fail with %s\n' "$expected" >&2
    exit 1
  fi
  grep -F -- "$expected" "$scratch/failed.stderr" >/dev/null
}
validate_install() {
  local prefix=$1
  [[ $("$prefix/bin/snug" --version) == 'snug 1.2.3' ]]
  SNUG_NO_UPDATE_CHECK=1 "$prefix/bin/snug" doctor --json | jq -e '.ok == true' >/dev/null
  jq -e '.schema == 2 and .kind == "homebrew" and .branch == "main"' \
    "$prefix/share/snug/.snug-install.json" >/dev/null
  [[ ! -e "$prefix/share/snug.previous" && ! -e "$prefix/share/.snug.update-lock" ]]
}

fresh="$scratch/prefix with spaces"
install_into "$fresh"
validate_install "$fresh"
cp -- "$fresh/bin/snug" "$scratch/baseline-launcher"

legacy="$scratch/legacy"
mkdir -p -- "$legacy/bin" "$legacy/share/snug"
printf '%s\n' '{"schema":1,"kind":"homebrew","branch":"main"}' > "$legacy/share/snug/.snug-install.json"
printf '%s\n' 'legacy reference' > "$legacy/share/snug/snug.py"
printf '#!/bin/bash\nprintf "snug 1.0.0\\n"\n' > "$legacy/bin/snug"
chmod 755 "$legacy/bin/snug"
FAIL_INSTALLED_PROBE=1 expect_failure 'Installed Snug failed' "$legacy"
[[ $("$legacy/bin/snug" --version) == 'snug 1.0.0' ]]
[[ -f "$legacy/share/snug/snug.py" && ! -e "$legacy/share/snug.previous" ]]
jq -e '.schema == 1' "$legacy/share/snug/.snug-install.json" >/dev/null
install_into "$legacy"
validate_install "$legacy"
[[ ! -e "$legacy/share/snug/snug.py" ]]

FAIL_INSTALLED_PROBE=1 expect_failure 'Installed Snug failed' "$fresh"
cmp "$fresh/bin/snug" "$scratch/baseline-launcher"
validate_install "$fresh"
FAIL_INSTALLED_PROBE=1 expect_failure 'Installed Snug failed' "$scratch/fresh-failure"
[[ ! -e "$scratch/fresh-failure/bin/snug" && ! -e "$scratch/fresh-failure/share/snug" ]]

cp -- "$MOCK_RELEASE/metadata.json" "$scratch/baseline-release"
jq '.assets[0].digest = "sha256:" + ("0" * 64)' "$scratch/baseline-release" > "$MOCK_RELEASE/metadata.json"
expect_failure 'wrong SHA-256 digest' "$fresh"
validate_install "$fresh"
jq '.assets[0].size += 1' "$scratch/baseline-release" > "$MOCK_RELEASE/metadata.json"
expect_failure 'wrong size' "$fresh"
jq '.assets += [.assets[0]]' "$scratch/baseline-release" > "$MOCK_RELEASE/metadata.json"
expect_failure 'Expected one verified upload' "$fresh"
cp -- "$scratch/baseline-release" "$MOCK_RELEASE/metadata.json"

MOCK_REDIRECT=https://github.com.attacker.invalid/fake expect_failure 'Redirects require an official GitHub HTTPS host' "$fresh"
! grep -F attacker.invalid "$MOCK_LOG"
mkdir -- "$fresh/share/.snug.update-lock"
expect_failure 'Another Snug installation or update' "$fresh"
rmdir -- "$fresh/share/.snug.update-lock"
mkdir -- "$fresh/share/snug/.repair-lock"
expect_failure 'A Snug dependency repair is in progress' "$fresh"
rmdir -- "$fresh/share/snug/.repair-lock"
mkdir -p -- "$scratch/unowned/share/snug"
expect_failure 'Cannot identify an installer-managed Snug directory' "$scratch/unowned"
[[ -d "$scratch/unowned/share/snug" ]]

cargo run --locked --offline --manifest-path "$packaging/Cargo.toml" -- 1.2.3 "$MOCK_RELEASE/snug" "$scratch/dist"
cmp "$scratch/dist/$release_name" "$MOCK_RELEASE/snug"
[[ -x "$scratch/dist/$release_name" ]]
if cargo run --locked --offline --manifest-path "$packaging/Cargo.toml" -- 1.2.3 "$MOCK_RELEASE/snug" "$scratch/dist"; then
  printf 'Expected release preparation to preserve an existing asset\n' >&2
  exit 1
fi
if cargo run --locked --offline --manifest-path "$packaging/Cargo.toml" -- 1.2.4 "$MOCK_RELEASE/snug" "$scratch/dist"; then
  printf 'Expected release preparation to reject a version mismatch\n' >&2
  exit 1
fi
if BROKEN_ROUND_TRIP=1 cargo run --locked --offline --manifest-path "$packaging/Cargo.toml" -- 1.2.3 "$MOCK_RELEASE/snug" "$scratch/broken-dist"; then
  printf 'Expected release preparation to reject incorrect extracted bytes\n' >&2
  exit 1
fi
printf 'Snug Rust installer and release validation passed the local fixture checks.\n'
