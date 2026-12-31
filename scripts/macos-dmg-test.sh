#!/bin/bash
# Tests the branches of macos-dmg.sh with stand-ins for the build, codesign,
# notarytool, stapler and spctl: nothing is compiled or sent to Apple, and the
# Keychain is not touched. Runs on Apple Silicon.
#
#   scripts/macos-dmg-test.sh
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd -P)"
work="$(mktemp -d "${TMPDIR:-/tmp}/boxfish-dmg-test.XXXXXX")"
work="$(cd "$work" && pwd -P)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/repo" "$work/repo/scripts" "$work/bin" "$work/state"

cp "$root/LICENSE" "$root/THIRD-PARTY-LICENSES.txt" "$work/repo/"
cp "$root/scripts/macos-app.sh" "$root/scripts/macos-dmg.sh" "$root/scripts/remap-rustc.sh" "$work/repo/scripts/"
printf '[workspace.package]\nversion = "9.9.9"\n' > "$work/repo/Cargo.toml"
echo target > "$work/repo/.gitignore"
git -C "$work/repo" init -q
git -C "$work/repo" add -A
git -C "$work/repo" -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -qm test
echo 'int main(void) { return 0; }' | cc -arch arm64 -x c - -o "$work/program"

stub() {
    { echo '#!/bin/bash'; cat; } > "$work/bin/$1"
    chmod +x "$work/bin/$1"
}
stub cargo <<'EOS'
if [[ "$1" == build ]]; then
    while [[ "$1" != --target-dir ]]; do shift; done
    mkdir -p "$2/release" && cp "$FAKE/program" "$2/release/boxfish"
fi
EOS
stub iconutil <<'EOS'
touch "$4"
EOS
stub security <<'EOS'
echo '  1) 1111111111111111111111111111111111111111 "Developer ID Application: Test Person (ABCDE12345)"'
echo '  2) 2222222222222222222222222222222222222222 "Apple Development: Test Person (FGHIJ67890)"'
echo '  3) 3333333333333333333333333333333333333333 "Apple Distribution: Test Person (ABCDE12345)"'
echo '     3 valid identities found'
EOS
stub codesign <<'EOS'
echo "codesign $*" >> "$FAKE/state/calls"
case " $* " in
*" --sign "*)
    previous=
    for word; do
        [[ "$previous" != --sign ]] || echo "$word" > "$FAKE/state/identity"
        previous="$word"
    done ;;
*" --entitlements "*) [[ "${FAKE_SIGNATURE:-}" != debug ]] || echo '<key>com.apple.security.get-task-allow</key>' ;;
*" --display "*)
    if [[ "$(cat "$FAKE/state/identity")" == - ]]; then
        printf 'Signature=adhoc\nTeamIdentifier=not set\n'
    else
        flags='0x10000(runtime)'
        [[ "${FAKE_SIGNATURE:-}" != plain ]] || flags='0x0(none)'
        echo "CodeDirectory v=20500 size=1 flags=$flags hashes=1"
        echo 'Authority=Developer ID Application: Test Person (ABCDE12345)'
        [[ "${FAKE_SIGNATURE:-}" == undated ]] || echo 'Timestamp=1 Jan 2000'
        echo 'TeamIdentifier=ABCDE12345'
    fi ;;
esac
EOS
stub xcrun <<'EOS'
case "$1" in
notarytool)
    echo "$1 $2 $(basename "$3")" >> "$FAKE/state/calls"
    if [[ "$2" == log ]]; then
        echo '{"teamId": "ABCDE12345", "issues": [{"message": "refused for Test Person (ABCDE12345)"}]}'
        exit 0
    fi
    kind="${3##*.}"
    case "${FAKE_NOTARY:-}" in
    reject-$kind) echo '{"id":"fake-id","status":"Invalid","message":"Test Person"}' ;;
    cut-$kind) echo 'Error: the connection was lost, TeamIdentifier=ABCDE12345' >&2; exit 1 ;;
    # TERM, not INT: a shell started in the background ignores INT.
    kill-$kind) kill -TERM "$PPID"; exit 143 ;;
    *) echo '{"id":"fake-id","status":"Accepted"}' ;;
    esac ;;
stapler)
    echo "$1 $2 $(basename "$3")" >> "$FAKE/state/calls"
    [[ "${FAKE_STAPLER:-}" != "$2-${3##*.}" ]] ;;
*) exec /usr/bin/xcrun "$@" ;;
esac
EOS
stub spctl <<'EOS'
echo "spctl $*" >> "$FAKE/state/calls"
echo 'accepted'
echo "source=${FAKE_SOURCE:-Notarized Developer ID}"
echo 'origin=Developer ID Application: Test Person (ABCDE12345)'
EOS

dmg="$work/repo/target/Boxfish-9.9.9-macos-arm64.dmg"
failures=0
# run NAME ok|fail|killed TEXT [VARIABLE=value…]: the script has to end that way,
# say TEXT, keep the certificate to itself and leave a dmg only on success.
run() {
    local name="$1" expected="$2" text="$3" status=0 outcome=ok problem=
    shift 3
    rm -f "$work/state/"*
    mkdir -p "$work/repo/target"
    echo stale > "$dmg"
    env -u BOXFISH_DIST_SIGN -u BOXFISH_NOTARY_PROFILE -u CARGO_TARGET_DIR \
        PATH="$work/bin:$PATH" FAKE="$work" "$@" \
        /bin/bash "$work/repo/scripts/macos-dmg.sh" > "$work/state/output" 2>&1 || status=$?
    [[ "$status" == 0 ]] || outcome=fail
    [[ "$status" != 143 ]] || outcome=killed
    [[ "$outcome" == "$expected" ]] || problem="код выхода $status"
    grep -qF -- "$text" "$work/state/output" || problem="нет текста «$text»"
    # A script that was stopped says nothing of its own and leaves nothing.
    if [[ "$expected" == killed ]]; then
        ! grep -q 'Apple не приняла' "$work/state/output" || problem="скрипт не прервался"
        ! ls -d "$work/repo/target"/macos-dmg.* >/dev/null 2>&1 || problem="осталась рабочая папка"
    fi
    ! grep -qE 'Test Person|ABCDE12345|1111111111' "$work/state/output" || problem="в выводе виден сертификат"
    if [[ "$expected" == ok ]]; then
        [[ -f "$dmg" && "$(cat "$dmg" 2>/dev/null | head -c 5)" != stale ]] || problem="нет dmg"
    elif [[ -f "$dmg" && "$text" != *BOXFISH_* ]]; then
        problem="остался dmg"
    fi
    if [[ -z "$problem" ]]; then
        echo "ok   $name"
    else
        echo "FAIL $name: $problem"
        sed 's/^/     /' "$work/state/output"
        failures=$((failures + 1))
    fi
}

both=(BOXFISH_DIST_SIGN=1111111111111111111111111111111111111111 BOXFISH_NOTARY_PROFILE=fake)

run "ad-hoc без переменных" ok "macOS заблокирует"
! grep -qE '^(notarytool|stapler|spctl)' "$work/state/calls" || { echo "FAIL ad-hoc обращается к Apple"; failures=$((failures + 1)); }
run "только сертификат" fail "без BOXFISH_NOTARY_PROFILE" BOXFISH_DIST_SIGN=1111111111111111111111111111111111111111
run "только профиль" fail "без BOXFISH_DIST_SIGN" BOXFISH_NOTARY_PROFILE=fake
run "успех" ok "нотаризовано Apple" "${both[@]}"
calls="$(grep -E '^(notarytool|stapler|spctl)' "$work/state/calls" | awk '{ print $1, $2, $NF }' | sed -E 's# /.*/# #')"
expected='notarytool submit Boxfish.zip
stapler staple Boxfish.app
stapler validate Boxfish.app
notarytool submit Boxfish.dmg
stapler staple Boxfish.dmg
stapler validate Boxfish.dmg
stapler validate Boxfish.app
spctl --assess Boxfish.app
stapler validate Boxfish.dmg
spctl --assess Boxfish.dmg'
[[ "$calls" == "$expected" ]] || { echo "FAIL порядок вызовов:"; echo "$calls"; failures=$((failures + 1)); }
signed="$(grep -c -e '--options runtime --timestamp --sign 1111111111' -e '--sign 1111111111111111111111111111111111111111 --timestamp ' "$work/state/calls")" || true
[[ "$signed" == 2 ]] || { echo "FAIL программа или dmg подписаны не так"; failures=$((failures + 1)); }
run "имя вместо SHA-1" ok "нотаризовано Apple" BOXFISH_DIST_SIGN="Test Person" BOXFISH_NOTARY_PROFILE=fake
run "Apple Development" fail "Developer ID Application из Связки" BOXFISH_DIST_SIGN=2222222222222222222222222222222222222222 BOXFISH_NOTARY_PROFILE=fake
run "Apple Distribution" fail "Developer ID Application из Связки" BOXFISH_DIST_SIGN=3333333333333333333333333333333333333333 BOXFISH_NOTARY_PROFILE=fake
run "отказ по программе" fail "Журнал Apple" "${both[@]}" FAKE_NOTARY=reject-zip
run "отказ по dmg" fail "Apple не приняла dmg (статус: Invalid)" "${both[@]}" FAKE_NOTARY=reject-dmg
run "обрыв связи" fail "статус: ответа нет" "${both[@]}" FAKE_NOTARY=cut-zip
run "обрыв на dmg" fail "статус: ответа нет" "${both[@]}" FAKE_NOTARY=cut-dmg
run "прерывание" killed "Нотаризация (dmg)" "${both[@]}" FAKE_NOTARY=kill-dmg
run "staple программы" fail "Не удалось прикрепить" "${both[@]}" FAKE_STAPLER=staple-app
run "validate dmg" fail "не прошла проверку" "${both[@]}" FAKE_STAPLER=validate-dmg
run "Gatekeeper" fail "не считает программу" "${both[@]}" FAKE_SOURCE="Developer ID"
run "без hardened runtime" fail "без hardened runtime" "${both[@]}" FAKE_SIGNATURE=plain
run "без метки времени" fail "нет защищённой метки времени" "${both[@]}" FAKE_SIGNATURE=undated
run "get-task-allow" fail "get-task-allow" "${both[@]}" FAKE_SIGNATURE=debug

[[ "$failures" == 0 ]] || { echo "Не прошло проверок: $failures" >&2; exit 1; }
echo "Все проверки прошли"
