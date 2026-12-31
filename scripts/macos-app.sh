#!/bin/bash
# Builds target/Boxfish.app: the release binary, the icon and a signature.
# Runs on macOS only and changes nothing outside target/.
#
#   scripts/macos-app.sh
#   open target/Boxfish.app
#
# It signs with the Apple Development certificate when the Keychain has
# exactly one, and ad-hoc (without a certificate) otherwise. BOXFISH_SIGN
# chooses: a name or SHA-1 of another certificate, or "-" for ad-hoc.
# BOXFISH_HARDENED=1, set by macos-dmg.sh for notarization, adds the hardened
# runtime and a secure timestamp. Boxfish needs no entitlements under it.
#
# The app carries LICENSE and THIRD-PARTY-LICENSES.txt. A build without the
# second one only warns; with BOXFISH_DIST=1, set by macos-dmg.sh for an app
# that will be given to others, it stops, and so does a stale Cargo.lock.
set -euo pipefail

cd "$(dirname "$0")/.."
if [[ "$(uname)" != Darwin ]]; then
    echo "Boxfish.app собирается только на macOS" >&2
    exit 1
fi

target="${CARGO_TARGET_DIR:-target}"
app="$target/Boxfish.app"
version="$(sed -nE 's/^version = "(.*)"$/\1/p' Cargo.toml | head -n 1)"
[[ -n "$version" ]] || { echo "В Cargo.toml не нашлась версия" >&2; exit 1; }

third_party=THIRD-PARTY-LICENSES.txt
dist="${BOXFISH_DIST:-}"
if [[ ! -f "$third_party" ]]; then
    if [[ "$dist" == 1 ]]; then
        echo "Нет $third_party: без лицензий зависимостей программу раздавать нельзя" >&2
        exit 1
    fi
    echo "Предупреждение: нет $third_party, в программе не будет лицензий зависимостей. Для своего Mac это не мешает, раздавать такую сборку нельзя." >&2
    third_party=
fi
locked=
[[ "$dist" != 1 ]] || locked=--locked

# A folder of its own: cargo does not rebuild when the wrapper changes, so
# nothing built without it may be reused.
build="$target/macos-release"
mkdir -p "$build"
absolute="$build"
[[ "$absolute" == /* ]] || absolute="$(pwd -P)/$absolute"
# remap-rustc.sh keeps the folders of this computer out of the binary. It calls
# the wrapper of RUSTC_WRAPPER or CARGO_BUILD_RUSTC_WRAPPER itself; one set
# only in a .cargo/config.toml is not used by this build.
BOXFISH_INNER_WRAPPER="${RUSTC_WRAPPER-${CARGO_BUILD_RUSTC_WRAPPER:-}}" BOXFISH_TARGET_DIR="$absolute" \
    RUSTC_WRAPPER="$(pwd -P)/scripts/remap-rustc.sh" \
    cargo build ${locked:+"$locked"} --release -p boxfish --target-dir "$build"

# Put together aside, so that a failed build leaves the old app alone.
work="$(mktemp -d "$target/macos-app.XXXXXX")"
trap 'rm -rf "$work"' EXIT
new="$work/Boxfish.app"
mkdir -p "$new/Contents/MacOS" "$new/Contents/Resources"
cp "$build/release/boxfish" "$new/Contents/MacOS/boxfish"

cargo run ${locked:+"$locked"} --quiet -p boxfish --example make_icon -- "$work/Boxfish.iconset"
iconutil --convert icns --output "$new/Contents/Resources/Boxfish.icns" "$work/Boxfish.iconset"

# Before the signature, which covers them.
cp LICENSE ${third_party:+"$third_party"} "$new/Contents/Resources/"

minos="$(otool -l "$new/Contents/MacOS/boxfish" | awk '$1 == "minos" { print $2; exit }')"
cat > "$new/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Boxfish</string>
  <key>CFBundleDisplayName</key><string>Boxfish</string>
  <key>CFBundleIdentifier</key><string>app.boxfish.Boxfish</string>
  <key>CFBundleExecutable</key><string>boxfish</string>
  <key>CFBundleIconFile</key><string>Boxfish</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleLocalizations</key><array><string>en</string><string>ru</string></array>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>${minos:-11.0}</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint -s "$new/Contents/Info.plist"

# The Keychain ties a saved password to the signature. An ad-hoc one makes
# every build a new program; a certificate of Apple keeps it the same one.
# The name of a certificate holds personal data, so it is never printed.
identity="${BOXFISH_SIGN:-}"
if [[ "$identity" == - ]]; then
    signed="без сертификата (ad-hoc), как просит BOXFISH_SIGN"
elif [[ -n "$identity" ]]; then
    signed="сертификатом из BOXFISH_SIGN"
else
    found="$(security find-identity -v -p codesigning |
        awk '/"Apple Development: / { print $2 }' | sort -u)"
    count="$(awk 'NF { n++ } END { print n + 0 }' <<< "$found")"
    if [[ "$count" == 1 ]]; then
        identity="$found"
        signed="сертификатом Apple Development"
    else
        identity=-
        if [[ "$count" == 0 ]]; then
            signed="без сертификата (ad-hoc): сертификата Apple Development не нашлось"
        else
            signed="без сертификата (ad-hoc): сертификатов Apple Development несколько ($count), выбери один в BOXFISH_SIGN"
        fi
    fi
fi
hardened=()
[[ "${BOXFISH_HARDENED:-}" != 1 ]] || hardened=(--options runtime --timestamp)
if ! codesign --force ${hardened[@]+"${hardened[@]}"} --sign "$identity" "$new"; then
    if [[ "${BOXFISH_HARDENED:-}" == 1 ]]; then
        echo "Не удалось подписать для раздачи: проверь сертификат и связь с сервером меток времени Apple" >&2
    else
        echo "Не удалось подписать. Прежняя подпись без сертификата: BOXFISH_SIGN=- scripts/macos-app.sh" >&2
    fi
    exit 1
fi
codesign --verify --deep --strict "$new"

rm -rf "$app"
mv "$new" "$app"
echo "Готово: $app"
echo "Подпись: $signed"
