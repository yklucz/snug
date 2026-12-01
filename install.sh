#!/usr/bin/env bash
set -Eeuo pipefail

API_URL=https://api.github.com/repos/yklucz/snug/releases/latest
RELEASE_URL=https://github.com/yklucz/snug/releases/download
METADATA_LIMIT=1048576
DOWNLOAD_LIMIT=16777216

die() { printf 'error: %s\n' "$*" >&2; exit 1; }

release_target() {
  case "$(uname -s):$(uname -m)" in
    Darwin:arm64) printf '%s\n' aarch64-apple-darwin ;;
    Darwin:x86_64) printf '%s\n' x86_64-apple-darwin ;;
    Linux:aarch64|Linux:arm64) printf '%s\n' aarch64-unknown-linux-gnu ;;
    Linux:x86_64) printf '%s\n' x86_64-unknown-linux-gnu ;;
    *) die 'No managed Rust release is available for this platform' ;;
  esac
}

byte_count() { wc -c < "$1" | tr -d '[:space:]'; }

official_url() {
  case "$1" in
    *[[:space:][:cntrl:]]*|*\\*|*\#*) return 1 ;;
    https://api.github.com/*|https://github.com/*|https://release-assets.githubusercontent.com/*|https://objects.githubusercontent.com/*) return 0 ;;
    *) return 1 ;;
  esac
}

download() {
  local url=$1 destination=$2 limit=$3 timeout=$4 accept=$5 response code redirect hop remaining
  local deadline=$((SECONDS + timeout))
  for ((hop = 0; hop <= 5; hop++)); do
    official_url "$url" || die 'Downloads require an official GitHub HTTPS host'
    remaining=$((deadline - SECONDS))
    [[ $remaining -gt 0 ]] || die 'The GitHub release download timed out'
    # The file size limit bounds responses without Content-Length on older curl versions.
    response=$(
      ulimit -f "$(((limit + 511) / 512))"
      curl --disable --silent --show-error --globoff --proto '=https' \
        --connect-timeout 5 --max-time "$remaining" --max-filesize "$limit" \
        --header "Accept: $accept" --header 'User-Agent: Snug-install' \
        --header 'X-GitHub-Api-Version: 2022-11-28' \
        --output "$destination" --write-out $'%{http_code}\n%{redirect_url}' "$url"
    ) || die 'Failed to download the official Snug release'
    code=${response%%$'\n'*}
    case "$code" in
      200)
        [[ $(byte_count "$destination") -le $limit ]] || die 'GitHub response exceeds its size limit'
        return ;;
      301|302|303|307|308)
        redirect=${response#*$'\n'}
        official_url "$redirect" || die 'Redirects require an official GitHub HTTPS host'
        url=$redirect ;;
      403|429) die 'GitHub rate limit reached. Try again later.' ;;
      404) die 'No published Snug release or binary asset was found' ;;
      *) die "GitHub returned HTTP $code" ;;
    esac
  done
  die 'Too many GitHub release redirects'
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum < "$1"
  else
    shasum -a 256 < "$1"
  fi
}

matches_platform() {
  local header
  header=$(LC_ALL=C od -An -N 20 -tx1 "$1" | tr -d '[:space:]') || return 1
  [[ ${#header} == 40 ]] || return 1
  case "$2" in
    aarch64-apple-darwin) [[ $header == cffaedfe0c000001????????02000000???????? ]] ;;
    x86_64-apple-darwin) [[ $header == cffaedfe07000001????????02000000???????? ]] ;;
    aarch64-unknown-linux-gnu) [[ $header == 7f454c46020101??????????????????0[23]00b700 ]] ;;
    x86_64-unknown-linux-gnu) [[ $header == 7f454c46020101??????????????????0[23]003e00 ]] ;;
  esac
}

probe() {
  local binary=$1 directory=$2 version=$3 actual
  actual=$(SNUG_NO_UPDATE_CHECK=1 SNUG_MANAGED_ROOT="$directory" "$binary" --version </dev/null) || return 1
  [[ $actual == "snug $version" ]] || return 1
  (
    # Keep diagnostic output bounded while checking the JSON health result.
    ulimit -f 2048
    SNUG_NO_UPDATE_CHECK=1 SNUG_MANAGED_ROOT="$directory" "$binary" doctor --json </dev/null > "$WORK/doctor.json"
  ) || return 1
  [[ $(byte_count "$WORK/doctor.json") -le $METADATA_LIMIT ]] || return 1
  jq -es 'length == 1 and (.[0].ok == true)' "$WORK/doctor.json" >/dev/null
}

exists() { [[ -e "$1" || -L "$1" ]]; }

check_owned_paths() {
  if exists "$APP_DIR"; then
    local marker="$APP_DIR/.snug-install.json"
    [[ -d "$APP_DIR" && ! -L "$APP_DIR" && -f "$marker" && ! -L "$marker" ]] \
      || die "Cannot identify an installer-managed Snug directory at $APP_DIR"
    [[ $(byte_count "$marker") -le 16384 ]] \
      && jq -es 'length == 1 and (.[0] | ((.schema == 1 or .schema == 2) and .kind == "homebrew" and .branch == "main"))' "$marker" >/dev/null \
      || die "Cannot identify an installer-managed Snug directory at $APP_DIR"
  elif exists "$LAUNCHER"; then
    die "The Snug launcher already exists at $LAUNCHER without a managed application directory"
  fi
  if exists "$LAUNCHER"; then
    [[ -f "$LAUNCHER" && ! -L "$LAUNCHER" ]] || die "Cannot replace the launcher at $LAUNCHER"
  fi
  [[ ! -e "$APP_DIR/.repair-lock" ]] || die 'A Snug dependency repair is in progress. Retry when it finishes.'
  ! exists "$BACKUP" || die "Resolve the earlier installation backup at $BACKUP before reinstalling"
}

cleanup() {
  local status=$? recovery=0
  trap - EXIT
  trap '' HUP INT TERM
  set +e
  if [[ $COMPLETE == 0 ]]; then
    if [[ $PUBLISHING_LAUNCHER == 1 ]] && ! exists "$NEW_LAUNCHER"; then
      if [[ -f "$LAUNCHER_WORK/previous" ]]; then
        mv -- "$LAUNCHER_WORK/previous" "$LAUNCHER" || recovery=1
      else
        rm -f -- "$LAUNCHER" || recovery=1
      fi
    fi
    if [[ $PUBLISHING_APP == 1 ]]; then
      if ! exists "$STAGED_APP" && exists "$APP_DIR"; then
        mv -- "$APP_DIR" "$STAGED_APP" || recovery=1
      fi
      if exists "$BACKUP"; then
        if exists "$APP_DIR"; then
          recovery=1
        else
          mv -- "$BACKUP" "$APP_DIR" || recovery=1
        fi
      fi
    fi
  elif exists "$BACKUP"; then
    rm -rf -- "$BACKUP" || printf 'Previous Snug installation retained at %s\n' "$BACKUP" >&2
  fi
  if [[ $recovery == 0 ]]; then
    [[ -z $WORK ]] || rm -rf -- "$WORK"
    [[ -z $LAUNCHER_WORK ]] || rm -rf -- "$LAUNCHER_WORK"
  else
    printf 'error: Installation rollback requires manual recovery. Check %s and %s\n' "$BACKUP" "$LAUNCHER_WORK" >&2
    status=1
  fi
  rmdir -- "$UPDATE_LOCK" 2>/dev/null || true
  exit "$status"
}

main() {
  [[ $# == 0 ]] || die 'The installer accepts no arguments. Set SNUG_PREFIX to choose the install location.'
  for tool in curl jq od; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
  done
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 \
    || die 'sha256sum or shasum is required'

  local target
  target=$(release_target) || exit 1
  PREFIX=${SNUG_PREFIX:-$HOME/.local}
  mkdir -p -- "$PREFIX/bin" "$PREFIX/share"
  PREFIX=$(cd -- "$PREFIX" && pwd -P)
  BIN_DIR=$PREFIX/bin
  APP_DIR=$PREFIX/share/snug
  LAUNCHER=$BIN_DIR/snug
  UPDATE_LOCK=$PREFIX/share/.snug.update-lock
  BACKUP=$APP_DIR.previous
  mkdir -- "$UPDATE_LOCK" 2>/dev/null || die 'Another Snug installation or update is in progress. Retry when it finishes.'

  WORK= LAUNCHER_WORK= STAGED_APP= NEW_LAUNCHER=
  COMPLETE=0 PUBLISHING_APP=0 PUBLISHING_LAUNCHER=0
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap 'exit 129' HUP
  check_owned_paths

  WORK=$(mktemp -d "$PREFIX/share/.snug-install.XXXXXX")
  LAUNCHER_WORK=$(mktemp -d "$BIN_DIR/.snug-launcher.XXXXXX")
  STAGED_APP=$WORK/app
  NEW_LAUNCHER=$LAUNCHER_WORK/snug
  mkdir -- "$STAGED_APP"

  local metadata=$WORK/release.json tag version name url encoded_tag encoded_name record size digest actual
  local stable='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
  printf '==> Downloading Snug\n'
  download "$API_URL" "$metadata" "$METADATA_LIMIT" 5 application/vnd.github+json
  tag=$(jq -ers 'select(length == 1) | .[0] | select(.draft == false and .prerelease == false) | .tag_name | strings' "$metadata") \
    || die 'No published stable Snug release was found'
  [[ ${#tag} -le 129 && $tag =~ $stable ]] || die 'The latest Snug release does not have a stable semantic version tag'
  version=${tag#v}
  name=snug-$version-$target
  encoded_tag=${tag//+/%2B}
  encoded_name=${name//+/%2B}
  url=$RELEASE_URL/$encoded_tag/$encoded_name
  record=$(jq -er --arg name "$name" --arg url "$url" --argjson limit "$DOWNLOAD_LIMIT" '
    [.assets | arrays | .[] | select(.name == $name)] | select(length == 1) | .[0]
    | select(.state == "uploaded" and .browser_download_url == $url)
    | select(.size | type == "number" and . == floor and . > 0 and . <= $limit)
    | select(.digest | type == "string" and test("\\Asha256:[0-9A-Fa-f]{64}\\z"))
    | [.size, (.digest | ltrimstr("sha256:") | ascii_downcase)] | @tsv
  ' "$metadata") || die "Expected one verified upload for $name. See the release assets for available platforms."
  IFS=$'\t' read -r size digest <<< "$record"

  download "$url" "$STAGED_APP/snug" "$size" 30 application/octet-stream
  [[ $(byte_count "$STAGED_APP/snug") == "$size" ]] || die 'The downloaded Snug binary has the wrong size'
  actual=$(sha256_of "$STAGED_APP/snug") || die 'Could not hash the downloaded Snug binary'
  [[ ${actual%% *} == "$digest" ]] || die 'The downloaded Snug binary has the wrong SHA-256 digest'
  matches_platform "$STAGED_APP/snug" "$target" || die 'The release asset is not a native executable for this platform'
  chmod 755 "$STAGED_APP/snug"
  printf '%s\n' '{"schema":2,"kind":"homebrew","branch":"main"}' > "$STAGED_APP/.snug-install.json"
  probe "$STAGED_APP/snug" "$STAGED_APP" "$version" \
    || die 'Staged Snug failed its offline startup checks. Check that a compatible libarchive is installed.'

  printf '#!/usr/bin/env bash\nexport SNUG_MANAGED_ROOT=%q\nexec %q "$@"\n' "$APP_DIR" "$APP_DIR/snug" > "$NEW_LAUNCHER"
  chmod 755 "$NEW_LAUNCHER"
  check_owned_paths
  if exists "$LAUNCHER"; then
    ln -- "$LAUNCHER" "$LAUNCHER_WORK/previous"
  fi
  PUBLISHING_APP=1
  if exists "$APP_DIR"; then
    mv -- "$APP_DIR" "$BACKUP"
  fi
  mv -- "$STAGED_APP" "$APP_DIR"
  PUBLISHING_LAUNCHER=1
  mv -f -- "$NEW_LAUNCHER" "$LAUNCHER"
  probe "$LAUNCHER" "$APP_DIR" "$version" || die 'Installed Snug failed its offline startup checks'
  COMPLETE=1

  printf '==> Installed Snug %s to %s\n' "$version" "$LAUNCHER"
  case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) printf '\nAdd this to your shell profile if needed:\n  export PATH=%q:"$PATH"\n\n' "$BIN_DIR" ;;
  esac
  printf 'Run: snug\n'
}

main "$@"
