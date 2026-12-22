# shellcheck shell=bash
# The build workspace shares a filesystem with the final install prefixes.
stage_workspace() {
    local root="$1"
    mkdir -p -- "$root"
    work=$(mktemp -d "$root/.stage.XXXXXX")
    trap 'rm -rf -- "$work"' EXIT
}

stage_source() {
    local directory="$1" url="$2" digest="$3"
    local archive="$work/${url##*/}"
    curl -fsSL -o "$archive" "$url"
    printf '%s  %s\n' "$digest" "$archive" | sha256sum --check
    mkdir -p -- "$directory"
    tar -C "$directory" --extract --file "$archive" --strip-components=1 --no-same-owner
}

stage_install() {
    local destination="$1"
    shift
    "$@"
    make -j"${CARGO_BUILD_JOBS:-6}"
    make install "DESTDIR=$destination"
}

stage_publish() {
    local destination="$1" prefix="$2"
    # Publish only a complete install. A competing success owns the prefix.
    mv -nT -- "$destination$prefix" "$prefix"
    [[ -d "$prefix" ]]
}
