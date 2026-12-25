# Shared pins for the production residue adapter extraction.
ruint_version=1.20.0
ruint_checksum=f5e99bff0393163bb25029a6af25d3d8d202ba5b5438a74d1bd8789f5c822970
ruint_macro_version=1.2.1
ruint_macro_checksum=48fd7bd8a6377e15ad9d42a8ec25371b94ddc67abe7c8b9127bec79bebaaae18

check_ruint_package() {
    local lock=$1 name=$2 version=$3 checksum=$4
    if ! awk -F'"' -v crate="$name" -v want_version="$version" -v want_checksum="$checksum" '
        function check_package() {
            if (name != crate) return
            count++
            if (version == want_version && checksum == want_checksum &&
                source == "registry+https://github.com/rust-lang/crates.io-index") matches++
        }
        /^\[\[package\]\]$/ {
            check_package()
            name = version = checksum = source = ""
        }
        /^name = "/ { name = $2 }
        /^version = "/ { version = $2 }
        /^checksum = "/ { checksum = $2 }
        /^source = "/ { source = $2 }
        END { check_package(); exit !(count == 1 && matches == 1) }
    ' "$lock"; then
        printf 'The pinned crates.io package %s %s does not match %s.\n' "$name" "$version" "$lock" >&2
        return 1
    fi
}

check_ruint_lock() {
    check_ruint_package "$1" ruint "$ruint_version" "$ruint_checksum" &&
        check_ruint_package "$1" ruint-macro "$ruint_macro_version" "$ruint_macro_checksum"
}

check_ruint_archives() (
    cd -- "$1"
    printf '%s  ruint-%s.crate\n%s  ruint-macro-%s.crate\n' \
        "$ruint_checksum" "$ruint_version" "$ruint_macro_checksum" "$ruint_macro_version" |
        sha256sum --check --strict
)
