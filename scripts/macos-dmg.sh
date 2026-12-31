#!/bin/bash
# Builds the disk image for other people's Macs:
# target/Boxfish-<version>-macos-arm64.dmg with Boxfish.app, a link to
# /Applications and the licenses. Runs on Apple Silicon only, from a tree
# without uncommitted changes, and changes nothing outside target/.
#
#   scripts/macos-dmg.sh
#
# The app is always signed ad-hoc: the signature of a personal certificate
# shows who its owner is. It is not notarized.
set -euo pipefail

cd "$(dirname "$0")/.."
fail() {
    echo "$1" >&2
    exit 1
}
[[ "$(uname)" == Darwin ]] || fail "dmg собирается только на macOS"
[[ "$(uname -m)" == arm64 ]] || fail "dmg собирается только на Mac с процессором Apple"
changes="$(git status --porcelain --untracked-files=normal)" || fail "Нужен репозиторий git: по нему проверяется, что правки закоммичены"
[[ -z "$changes" ]] || fail "Есть незакоммиченные правки, dmg из них не собирается:
$changes"

version="$(sed -nE 's/^version = "(.*)"$/\1/p' Cargo.toml | head -n 1)"
[[ -n "$version" ]] || fail "В Cargo.toml не нашлась версия"

target="${CARGO_TARGET_DIR:-target}"
mkdir -p "$target"
dmg="$target/Boxfish-$version-macos-arm64.dmg"
# A failed run must not leave an earlier image that looks like its result.
rm -f "$dmg"

# A folder of its own, so that target/Boxfish.app stays as it was.
dist="$target/macos-dist"
CARGO_TARGET_DIR="$dist" BOXFISH_SIGN=- BOXFISH_DIST=1 scripts/macos-app.sh
app="$dist/Boxfish.app"

work="$(mktemp -d "$target/macos-dmg.XXXXXX")"
work="$(cd "$work" && pwd -P)"
mounted=
cleanup() {
    # Never delete the folder while the image is still mounted inside it.
    if [[ -n "$mounted" ]]; then
        hdiutil detach -quiet "$work/volume" || hdiutil detach -quiet -force "$work/volume" || {
            echo "Не удалось отключить том $work/volume" >&2
            return
        }
    fi
    rm -rf "$work"
}
trap cleanup EXIT

mkdir "$work/image" "$work/volume"
ditto "$app" "$work/image/Boxfish.app"
ln -s /Applications "$work/image/Applications"
cp LICENSE THIRD-PARTY-LICENSES.txt "$work/image/"
hdiutil create -quiet -volname "Boxfish $version" -srcfolder "$work/image" \
    -fs HFS+ -format UDZO "$work/Boxfish.dmg"

# The checks look at what the image holds, not at what was meant to go in.
hdiutil attach -quiet -readonly -nobrowse -mountpoint "$work/volume" "$work/Boxfish.dmg"
mounted=1
packed="$work/volume/Boxfish.app"

for file in LICENSE THIRD-PARTY-LICENSES.txt; do
    cmp -s "$file" "$work/volume/$file" || fail "В образе нет файла $file"
    cmp -s "$file" "$packed/Contents/Resources/$file" || fail "В программе нет файла $file"
done

[[ "$(lipo -archs "$packed/Contents/MacOS/boxfish")" == arm64 ]] ||
    fail "Программа собрана не для процессора Apple"

codesign --verify --deep --strict "$packed" || fail "Подпись программы не прошла проверку"
# Kept in a variable and never printed: a certificate names its owner.
signature="$(codesign --display --verbose=4 "$packed" 2>&1)"
grep -qx 'Signature=adhoc' <<< "$signature" || fail "Подпись программы не ad-hoc"
! grep -q '^Authority=' <<< "$signature" || fail "В подписи программы есть сертификат"
! grep '^TeamIdentifier=' <<< "$signature" | grep -qvx 'TeamIdentifier=not set' ||
    fail "В подписи программы есть TeamIdentifier"

# No folder of this computer may be inside, as it can carry the user's name.
# Boxfish itself has the text "/Volumes/" for its file panel, so the disks of
# this computer are looked for by name.
paths=(-e /Users/ -e "$PWD" -e "$(pwd -P)" -e "$(cd "$dist" && pwd -P)")
for folder in "${HOME:-}" "${CARGO_HOME:-}" "${RUSTUP_HOME:-}" /Volumes/*; do
    [[ -z "$folder" || "$folder" == / || "$folder" == '/Volumes/*' ]] || paths+=(-e "$folder")
done
status=0
found="$(cd "$work/volume" && LC_ALL=C grep -rlaF "${paths[@]}" Boxfish.app)" || status=$?
[[ "$status" != 0 ]] || fail "В программе остались пути с этого компьютера, в файлах:
$found"
[[ "$status" == 1 ]] || fail "Не удалось проверить программу на пути с этого компьютера"

hdiutil detach -quiet "$work/volume"
mounted=
mv "$work/Boxfish.dmg" "$dmg"

echo "Готово: $dmg"
echo "Размер: $(stat -f %z "$dmg") байт"
echo "SHA-256: $(shasum -a 256 "$dmg" | awk '{ print $1 }')"
