#!/usr/bin/env bash
# Install the pinned Aeneas verification tools in a local cache.
set -euo pipefail

die() { printf '%s\n' "$*" >&2; exit 1; }

[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] ||
    die "Aeneas setup requires Linux x86_64."

aeneas_tag=nightly-2026.12.23-6aaefc2
lean_version=4.36.0
rust_channel=nightly-2026-11-25
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
source "$script_dir/ruint-archives.sh"
check_ruint_lock "$script_dir/../../../../Cargo.lock"
cache=${AENEAS_HOME:-${XDG_CACHE_HOME:-$HOME/.cache}/kaspa-field-tower/aeneas-6aaefc2}
mkdir -p -- "$cache/archives"
cache=$(realpath -- "$cache")
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
for tool in curl flock git python3 rustup sha256sum tar zstd; do
    command -v "$tool" >/dev/null || die "Aeneas setup requires $tool."
done

exec 9>"$cache/.setup.lock"
flock -w 30 9 || die "Another Aeneas setup is using $cache."
tmp=$(mktemp -d "$cache/.setup.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

check_archive() {
    local sum
    sum=$(sha256sum < "$2")
    [[ ${sum%% *} == "$1" ]] || die "SHA-256 mismatch for $2."
}

cache_release() {
    local url=$1 checksum=$2 archive
    archive="$cache/archives/${url##*/}"
    if [[ ! -f $archive ]]; then
        curl --fail --silent --show-error --location --retry 2 --output "$tmp/download" "$url"
        check_archive "$checksum" "$tmp/download"
        mv -- "$tmp/download" "$archive"
    else
        check_archive "$checksum" "$archive"
    fi
}

unpack_release() {
    cache_release "$1" "$2"
    tar --extract --file "$cache/archives/${1##*/}" --directory "$3" --no-same-owner
}

# Cache the published sources used by the production and historical captures.
cache_crate() {
    local archive="$1-$2.crate" checksum=${3:-} candidate
    if [[ -z $checksum ]]; then
        checksum=$(awk -v archive="$archive" '$2 == archive { print $1 }' "$script_dir/historical-limbs.sha256")
    fi
    [[ $checksum =~ ^[a-f0-9]{64}$ ]] || die "Expected one pinned checksum for $archive."
    if [[ ! -f $cache/archives/$archive ]]; then
        for candidate in "${CARGO_HOME:-$HOME/.cargo}"/registry/cache/*/"$archive"; do
            [[ -f $candidate ]] || continue
            cp -- "$candidate" "$tmp/download"
            check_archive "$checksum" "$tmp/download"
            mv -- "$tmp/download" "$cache/archives/$archive"
            break
        done
    fi
    cache_release "https://static.crates.io/crates/$1/$archive" "$checksum"
}
cache_crate crypto-bigint 0.5.2
cache_crate subtle 2.6.1
cache_crate ruint "$ruint_version" "$ruint_checksum"
cache_crate ruint-macro "$ruint_macro_version" "$ruint_macro_checksum"

lean_dir="lean-$lean_version-linux"
if [[ ! -e $cache/bin ]]; then
    mkdir -- "$tmp/bin"
    unpack_release "https://github.com/AeneasVerif/aeneas/releases/download/$aeneas_tag/aeneas-linux-x86_64.tar.gz" \
        cbbae7f09a6f5d4c32faf0f6a6ab62ab0b249f576a09bab44f4c0368f964b2dc "$tmp/bin"
    mv -T -- "$tmp/bin" "$cache/bin"
fi
if [[ ! -e $cache/$lean_dir ]]; then
    unpack_release "https://github.com/leanprover/lean4/releases/download/v$lean_version/$lean_dir.tar.zst" \
        2b7ab1ed8b92d2e6abfaf41344823b510064dbc9c0260cac73eb496ab2dea6eb "$tmp"
    mv -T -- "$tmp/$lean_dir" "$cache/$lean_dir"
fi

backend="$cache/bin/backends/lean"
[[ -x $cache/bin/charon && -x $cache/bin/charon-driver && -f $backend/.lake/build/lib/lean/Aeneas.olean ]] ||
    die "Incomplete Aeneas bundle in $cache/bin."
[[ $("$cache/bin/aeneas" -version) == "aeneas $aeneas_tag" ]] || die "Wrong Aeneas version in $cache/bin."
[[ $("$cache/$lean_dir/bin/lean" --version) == "Lean (version $lean_version,"* ]] ||
    die "Wrong Lean version in $cache/$lean_dir."

export RUSTUP_HOME="$cache/rustup" MATHLIB_CACHE_DIR="$cache/math-cache" GIT_TERMINAL_PROMPT=0
export PATH="$cache/$lean_dir/bin:$PATH"
unset LEAN_PATH LEAN_SRC_PATH LEAN_SYSROOT
installed=$(rustup component list --toolchain "$rust_channel" --installed 2>/dev/null || true)
if ! grep -qxF rustc-dev-x86_64-unknown-linux-gnu <<< "$installed" ||
   ! grep -qxF llvm-tools-x86_64-unknown-linux-gnu <<< "$installed" ||
   ! grep -qxF rust-src <<< "$installed"; then
    rustup toolchain install "$rust_channel" --profile minimal --component rustc-dev,llvm-tools,rust-src --no-self-update
fi

cd -- "$backend"
mkdir -p -- .lake/packages
python3 - <<'PY' > "$tmp/packages"
import json
from pathlib import Path

for package in json.loads(Path("lake-manifest.json").read_text())["packages"]:
    print(package["name"], package["url"], package["rev"], sep="\t")
PY
while IFS=$'\t' read -r name url rev; do
    dest=".lake/packages/$name"
    if [[ -e $dest ]]; then
        [[ $(git -C "$dest" rev-parse --show-toplevel) == "$backend/$dest" &&
           $(git -C "$dest" rev-parse HEAD) == "$rev" ]] || die "Unexpected checkout at $backend/$dest."
        continue
    fi
    git init --quiet "$tmp/$name"
    git -C "$tmp/$name" remote add origin "$url"
    git -C "$tmp/$name" -c credential.helper= fetch --quiet --no-tags --depth 1 origin "$rev"
    git -C "$tmp/$name" checkout --quiet --detach FETCH_HEAD
    mv -T -- "$tmp/$name" "$dest"
done < "$tmp/packages"

printf 'import Aeneas\nimport Mathlib.Data.Nat.ModEq\n' > "$tmp/Check.lean"
if ! lake env lean "$tmp/Check.lean" >/dev/null 2>&1; then
    find Aeneas* -type f -name '*.lean' -exec awk '
        /^[[:space:]]*((public|meta)[[:space:]]+)*import[[:space:]]/ {
            for (i = 1; i < NF; ++i) if ($i == "import") {
                if ($(i + 1) ~ /^(Mathlib|Batteries|Qq|Aesop)(\.|$)/) print $(i + 1)
                break
            }
        }
    ' {} + | sort -u > "$tmp/modules"
    mapfile -t modules < "$tmp/modules"
    (( ${#modules[@]} )) || die "No cacheable imports found in $backend."
    lake exe cache get Mathlib.Data.Nat.ModEq "${modules[@]}"
fi
lake env printenv LEAN_PATH > "$tmp/leanpath"
LEAN_PATH=$(<"$tmp/leanpath") lean "$tmp/Check.lean"
mv -T -- "$tmp/leanpath" "$cache/leanpath"
printf 'Aeneas setup ready in %s\n' "$cache"
