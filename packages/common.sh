# For package-mac.sh and package-windows.sh: builds away from the home folder and without its paths, as they would be
# in the programs that others get.
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="$PWD/target/packages"
export CARGO_TARGET_DIR="${BUILD:-/private/tmp/busmix-packages}"
# the last one that fits counts
REMAP="--remap-path-prefix=$HOME=/home --remap-path-prefix=$PWD=/busmix --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
export REMAP
mkdir -p "$out"
[ -z "$(git status --porcelain)" ] || echo "Not everything is committed: the source archive won't match" >&2

# no_paths <file>...: fails if one still knows whose computer it was built on
no_paths() {
    for file in "$@"; do
        if LC_ALL=C grep -aq "$(basename "$HOME")" "$file"; then
            echo "$file has the name of the home folder in it" >&2
            return 1
        fi
    done
}
