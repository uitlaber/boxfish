#!/bin/bash
# Builds the disk image for other people's Macs:
# target/Boxfish-<version>-macos-arm64.dmg with Boxfish.app, a link to
# /Applications and the licenses. Runs on Apple Silicon only, from a tree
# without uncommitted changes, and changes nothing outside target/.
#
#   scripts/macos-dmg.sh
#
# For others to download, set both:
#   BOXFISH_DIST_SIGN      SHA-1 or name of a "Developer ID Application"
#                          certificate
#   BOXFISH_NOTARY_PROFILE a profile of notarytool in the Keychain
# The app and the image are then signed with it, notarized by Apple and
# stapled. Without both the app is signed ad-hoc and macOS blocks it after a
# download. The name of the certificate is never printed.
set -euo pipefail

cd "$(dirname "$0")/.."
fail() {
    echo "$1" >&2
    exit 1
}
[[ "$(uname)" == Darwin ]] || fail "dmg собирается только на macOS"
[[ "$(uname -m)" == arm64 ]] || fail "dmg собирается только на Mac с процессором Apple"
sign="${BOXFISH_DIST_SIGN:-}"
profile="${BOXFISH_NOTARY_PROFILE:-}"
[[ -z "$sign" || -n "$profile" ]] ||
    fail "Задан BOXFISH_DIST_SIGN без BOXFISH_NOTARY_PROFILE: нужны оба или ни одного"
[[ -n "$sign" || -z "$profile" ]] ||
    fail "Задан BOXFISH_NOTARY_PROFILE без BOXFISH_DIST_SIGN: нужны оба или ни одного"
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

# The name and the team of the certificate are personal data. Whatever a tool
# says passes through redact.
private=()
redact() {
    local line word
    while IFS= read -r line || [[ -n "$line" ]]; do
        for word in ${private[@]+"${private[@]}"}; do
            line="${line//"$word"/<скрыто>}"
        done
        printf '%s\n' "$line"
    done | LC_ALL=C sed -E \
        -e 's/((Developer ID Application|Developer ID Installer|Apple Development|Apple Distribution): )[^"]*/\1<скрыто>/g' \
        -e 's/(TeamIdentifier=|"?teamId"?[=: ]+"?)[A-Z0-9]{10}/\1<скрыто>/g' \
        -e 's/\([A-Z0-9]{10}\)/(<скрыто>)/g' \
        -e 's/[0-9A-Fa-f]{40}/<скрыто>/g'
}

# Found before the long build. Only Developer ID Application passes: Apple
# does not notarize the other kinds.
identity=-
if [[ -n "$sign" ]]; then
    wanted="$(tr '[:lower:]' '[:upper:]' <<< "$sign")"
    # Lines of "SHA-1<tab>name".
    certificates="$(security find-identity -v -p codesigning |
        sed -nE 's/^ *[0-9]+\) ([0-9A-F]{40}) "(Developer ID Application: .*)"$/\1	\2/p' | sort -u)"
    matches="$(SIGN="$sign" SHA="$wanted" awk -F '\t' \
        '$1 == ENVIRON["SHA"] || index($2, ENVIRON["SIGN"])' <<< "$certificates")"
    [[ -n "$matches" ]] ||
        fail "BOXFISH_DIST_SIGN не называет действующий сертификат Developer ID Application из Связки ключей"
    [[ "$(wc -l <<< "$matches" | tr -d ' ')" == 1 ]] ||
        fail "Под BOXFISH_DIST_SIGN подходят несколько сертификатов: укажи SHA-1 одного из них"
    identity="${matches%%	*}"
    full="${matches#*	}"
    owner="${full#Developer ID Application: }"
    # The longest first, so that no part of a name is left behind.
    private=("$full" "$owner" "${owner% (*}")
    team="$(sed -nE 's/.*\(([A-Z0-9]{10})\)$/\1/p' <<< "$owner")"
    [[ -z "$team" ]] || private+=("$team")
    private+=("$sign" "$identity")
fi

# A folder of its own, so that target/Boxfish.app stays as it was.
dist="$target/macos-dist"
hardened=
[[ -z "$sign" ]] || hardened=1
CARGO_TARGET_DIR="$dist" BOXFISH_SIGN="$identity" BOXFISH_HARDENED="$hardened" BOXFISH_DIST=1 \
    scripts/macos-app.sh 2>&1 | redact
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

# Runs a command quietly and shows what it said, redacted, only if it failed.
quietly() {
    local said
    said="$("$@" 2>&1)" || {
        redact <<< "$said" >&2
        return 1
    }
}

# The signature of a Developer ID certificate, not merely of one of Apple.
developer_id='anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists'
check_developer_id() {
    local what="$2" signature
    quietly codesign --verify --deep --strict "$1" || fail "Подпись ($what) не прошла проверку"
    quietly codesign --verify -R="$developer_id" "$1" ||
        fail "Подпись ($what) не Developer ID Application"
    signature="$(codesign --display --verbose=4 "$1" 2>&1)"
    [[ "$(grep -m 1 '^Authority=' <<< "$signature")" == "Authority=Developer ID Application: "* ]] ||
        fail "Подпись ($what) не Developer ID Application"
    grep -q '^Timestamp=' <<< "$signature" || fail "В подписи ($what) нет защищённой метки времени"
}

check_app_signature() {
    local signature entitlements
    check_developer_id "$1" "программа"
    signature="$(codesign --display --verbose=4 "$1" 2>&1)"
    grep -qE '^CodeDirectory .*flags=0x[0-9a-f]+\([^)]*runtime' <<< "$signature" ||
        fail "Программа подписана без hardened runtime"
    entitlements="$(codesign --display --entitlements - --xml "$1" 2>/dev/null)" ||
        fail "Не удалось прочитать entitlements программы"
    ! grep -q 'get-task-allow' <<< "$entitlements" ||
        fail "В программе есть entitlement get-task-allow, раздавать такую нельзя"
}

# Sends a file to Apple and waits. The status is read from the answer:
# notarytool may succeed as a command when Apple refused the file.
notarize() {
    local file="$1" what="$2" status=0 id verdict
    echo "Нотаризация ($what): отправляю в Apple и жду ответа, обычно это несколько минут"
    xcrun notarytool submit "$file" --keychain-profile "$profile" --wait --output-format json \
        > "$work/notary.json" 2> "$work/notary.err" || status=$?
    id="$(plutil -extract id raw -o - "$work/notary.json" 2>/dev/null)" || id=
    verdict="$(plutil -extract status raw -o - "$work/notary.json" 2>/dev/null)" || verdict=
    [[ "$status" != 0 || "$verdict" != Accepted ]] || return 0
    cat "$work/notary.err" "$work/notary.json" | redact >&2
    if [[ -n "$id" ]]; then
        echo "Журнал Apple (notarytool log):" >&2
        xcrun notarytool log "$id" --keychain-profile "$profile" 2>&1 | redact >&2 ||
            echo "Журнал получить не удалось" >&2
    fi
    fail "Apple не приняла $what (статус: ${verdict:-ответа нет}), dmg не собран"
}

staple() {
    quietly xcrun stapler staple "$1" || fail "Не удалось прикрепить отметку нотаризации ($2)"
    quietly xcrun stapler validate "$1" || fail "Отметка нотаризации ($2) не прошла проверку"
}

# Asks Gatekeeper, as it would after a download.
assess() {
    local what="$1" said
    shift
    said="$(spctl --assess --verbose=4 "$@" 2>&1)" || {
        redact <<< "$said" >&2
        fail "Gatekeeper не принимает $what"
    }
    grep -qx 'source=Notarized Developer ID' <<< "$said" || {
        redact <<< "$said" >&2
        fail "Gatekeeper не считает $what нотаризованным Developer ID"
    }
}

# The app gets a ticket of its own: once dragged out of the image it has to
# open even on a Mac that cannot reach Apple.
if [[ -n "$sign" ]]; then
    check_app_signature "$app"
    ditto -c -k --keepParent "$app" "$work/Boxfish.zip"
    notarize "$work/Boxfish.zip" "программу"
    staple "$app" "программа"
fi

mkdir "$work/image" "$work/volume"
ditto "$app" "$work/image/Boxfish.app"
ln -s /Applications "$work/image/Applications"
cp LICENSE THIRD-PARTY-LICENSES.txt "$work/image/"
hdiutil create -quiet -volname "Boxfish $version" -srcfolder "$work/image" \
    -fs HFS+ -format UDZO "$work/Boxfish.dmg"
if [[ -n "$sign" ]]; then
    quietly codesign --sign "$identity" --timestamp "$work/Boxfish.dmg" || fail "Не удалось подписать dmg"
    notarize "$work/Boxfish.dmg" "dmg"
    staple "$work/Boxfish.dmg" "dmg"
fi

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

if [[ -n "$sign" ]]; then
    check_app_signature "$packed"
    quietly xcrun stapler validate "$packed" || fail "У программы в образе нет отметки нотаризации"
    assess "программу" --type execute "$packed"
    check_developer_id "$work/Boxfish.dmg" "dmg"
    quietly xcrun stapler validate "$work/Boxfish.dmg" || fail "У dmg нет отметки нотаризации"
    assess "dmg" --type open --context context:primary-signature "$work/Boxfish.dmg"
else
    codesign --verify --deep --strict "$packed" || fail "Подпись программы не прошла проверку"
    # Kept in a variable and never printed: a certificate names its owner.
    signature="$(codesign --display --verbose=4 "$packed" 2>&1)"
    grep -qx 'Signature=adhoc' <<< "$signature" || fail "Подпись программы не ad-hoc"
    ! grep -q '^Authority=' <<< "$signature" || fail "В подписи программы есть сертификат"
    ! grep '^TeamIdentifier=' <<< "$signature" | grep -qvx 'TeamIdentifier=not set' ||
        fail "В подписи программы есть TeamIdentifier"
fi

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
if [[ -n "$sign" ]]; then
    echo "Подпись: Developer ID, нотаризовано Apple"
else
    echo "Подпись: без сертификата (ad-hoc), не нотаризовано: после скачивания macOS заблокирует эту программу."
    echo "Чтобы macOS её не блокировала, задай BOXFISH_DIST_SIGN и BOXFISH_NOTARY_PROFILE, см. docs/macos.md"
fi
