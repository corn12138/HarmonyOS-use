#!/bin/sh
set -eu

version=v0.2.0-preview.1
bin_dir=$HOME/.local/bin
data_dir=${XDG_DATA_HOME:-$HOME/.local/share}/harmonyos-use
client=
from_dir=
fail() { echo "HarmonyOS-use: $*" >&2; exit 1; }
while [ "$#" -gt 0 ]; do
    case "$1" in
        --client|--bin-dir|--data-dir|--from-dir|--version)
            [ "$#" -ge 2 ] || fail "$1 needs a value"
            case "$1" in
                --client) client=$2 ;; --bin-dir) bin_dir=$2 ;; --data-dir) data_dir=$2 ;;
                --from-dir) from_dir=$2 ;; --version) version=$2 ;;
            esac
            shift 2 ;;
        --help|-h) echo 'install.sh [--client codex|claude-code|claude-desktop|deepseek-harness|antigravity] [--bin-dir PATH] [--data-dir PATH] [--from-dir DIR] [--version TAG]'; exit 0 ;;
        *) fail "unknown option $1" ;;
    esac
done
case "$version" in v[0-9]*) ;; *) fail "invalid version" ;; esac
case "$version" in *[!a-zA-Z0-9.-]*) fail "invalid version" ;; esac
case "$client" in ''|codex|claude|claude-code|claude-desktop|deepseek-harness|antigravity|generic) ;; *) fail "unknown client: $client" ;; esac
os=$(uname -s)
case "$os/$(uname -m)" in
    Darwin/arm64) platform=darwin-arm64 ;;
    Darwin/x86_64) platform=darwin-x86_64 ;;
    Linux/x86_64) platform=linux-x86_64 ;;
    *) fail "use the source installation for this architecture" ;;
esac

mkdir -p "$bin_dir" "$data_dir/releases"
bin_dir=$(CDPATH='' cd -- "$bin_dir" && pwd -P)
data_dir=$(CDPATH='' cd -- "$data_dir" && pwd -P)
for tool in hmos hm-mcp; do
    existing=$bin_dir/$tool
    if [ -e "$existing" ] || [ -L "$existing" ]; then
        [ "$(readlink "$existing" 2>/dev/null || true)" = "$data_dir/current/$tool" ] ||
            fail "$existing belongs to another installation. Choose --bin-dir or move that file."
    fi
done
[ ! -e "$data_dir/current" ] || [ -L "$data_dir/current" ] || fail "$data_dir/current is not a managed link"
tmp=$(mktemp -d "$data_dir/.install.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
archive=harmonyos-use-$platform.tar.gz
for file in "$archive" "$archive.sha256"; do
    if [ -n "$from_dir" ]; then
        cp "$from_dir/$file" "$tmp/$file"
    else
        curl -qfLSs --retry 3 "https://github.com/corn12138/HarmonyOS-use/releases/download/$version/$file" -o "$tmp/$file"
    fi
done
expected=$(awk 'NR == 1 { print $1 }' "$tmp/$archive.sha256")
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$tmp/$archive" | cut -c 1-64)
else
    actual=$(shasum -a 256 "$tmp/$archive" | cut -c 1-64)
fi
[ "$expected" = "$actual" ] || fail 'SHA-256 verification failed'
release=
for cached in "$data_dir/releases/$version-$actual."*/package; do
    if [ -x "$cached/hmos" ] && [ -x "$cached/hm-mcp" ]; then release=$cached; break; fi
done
if [ -z "$release" ]; then
    mkdir "$tmp/package"
    tar -xzf "$tmp/$archive" -C "$tmp/package"
    [ -x "$tmp/package/hmos" ] && [ -x "$tmp/package/hm-mcp" ] || fail 'missing executables'
    # Both binaries always switch together, including during concurrent installs.
    release=$(mktemp -d "$data_dir/releases/$version-$actual.XXXXXXXX")
    mv "$tmp/package" "$release/package"
    release=$release/package
fi
ln -s "$release" "$tmp/current"
if [ "$os" = Darwin ]; then mv -fh "$tmp/current" "$data_dir/current"; else mv -Tf "$tmp/current" "$data_dir/current"; fi
for tool in hmos hm-mcp; do
    ln -s "$data_dir/current/$tool" "$bin_dir/$tool" 2>/dev/null ||
        [ "$(readlink "$bin_dir/$tool")" = "$data_dir/current/$tool" ] || fail "unable to link $tool"
done
"$bin_dir/hmos" --version
echo "Binaries: $bin_dir   Guide: $data_dir/current/docs/使用规范.md"
case ":$PATH:" in *":$bin_dir:"*) ;; *) echo "Add $bin_dir to PATH, or run $bin_dir/hmos directly." ;; esac
if [ -n "$client" ]; then "$bin_dir/hmos" setup "$client"; fi
