#!/bin/sh
# Notarize a Developer ID signed gideon .dmg with Apple, then staple the
# ticket to it so Gatekeeper accepts it offline too.
#
#   scripts/notarize-macos.sh [--keychain-profile NAME] path/to/gideon.dmg
#
# Credentials, one of:
# - an App Store Connect API key (what the release workflow uses):
#     NOTARY_KEY_P8     the .p8 key's contents (PEM text, or base64 of it),
#                       or NOTARY_KEY_PATH: the path of the .p8 file
#     NOTARY_KEY_ID     the key's ID (10 characters)
#     NOTARY_ISSUER_ID  the issuer ID (a UUID) from the same page
# - --keychain-profile NAME (or NOTARY_KEYCHAIN_PROFILE): a profile saved
#   with `xcrun notarytool store-credentials NAME`, for local use.
#
# Submits with `notarytool submit --wait`; on anything but "Accepted" it
# prints Apple's log for the submission and exits non-zero. Then
# `stapler staple` and `stapler validate`. A key from NOTARY_KEY_P8 is
# written to a private temp file that is removed on exit. Secrets are never
# echoed. docs/MACOS_SIGNING.md has the one-time setup.
set -eu
set +x

profile="${NOTARY_KEYCHAIN_PROFILE:-}"
dmg=""
while [ $# -gt 0 ]; do
    case "$1" in
        --keychain-profile) profile="${2:?--keychain-profile needs a name}"; shift 2 ;;
        -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "notarize-macos: unknown option $1" >&2; exit 2 ;;
        *)
            [ -z "$dmg" ] || { echo "notarize-macos: too many arguments" >&2; exit 2; }
            dmg="$1"; shift ;;
    esac
done
[ -n "$dmg" ] || { echo "usage: scripts/notarize-macos.sh [--keychain-profile NAME] path/to/gideon.dmg" >&2; exit 2; }
[ -f "$dmg" ] || { echo "notarize-macos: no such file: $dmg" >&2; exit 2; }

work="$(mktemp -d "${TMPDIR:-/tmp}/gideon-notarize.XXXXXX")"
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT TERM
chmod 700 "$work"

key_file=""
if [ -z "$profile" ]; then
    # Explicit checks: ${VAR:?} under an EXIT trap exits 0 in macOS /bin/sh.
    for name in NOTARY_KEY_ID NOTARY_ISSUER_ID; do
        eval "value=\${$name:-}"
        [ -n "$value" ] || { echo "notarize-macos: set $name (or pass --keychain-profile)" >&2; exit 2; }
    done
    # Pasted IDs often carry a trailing newline.
    NOTARY_KEY_ID="$(printf '%s' "$NOTARY_KEY_ID" | tr -d '[:space:]')"
    NOTARY_ISSUER_ID="$(printf '%s' "$NOTARY_ISSUER_ID" | tr -d '[:space:]')"
    if [ -n "${NOTARY_KEY_P8:-}" ]; then
        key_file="$(mktemp "$work/key.XXXXXX")"
        chmod 600 "$key_file"
        case "$NOTARY_KEY_P8" in
            *"BEGIN PRIVATE KEY"*) printf '%s\n' "$NOTARY_KEY_P8" >"$key_file" ;;
            *) printf '%s' "$NOTARY_KEY_P8" | base64 --decode >"$key_file" 2>/dev/null || {
                   echo "notarize-macos: NOTARY_KEY_P8 is neither a PEM key nor base64 of one" >&2
                   exit 2
               } ;;
        esac
        grep -q "BEGIN PRIVATE KEY" "$key_file" || {
            echo "notarize-macos: NOTARY_KEY_P8 does not hold a .p8 private key" >&2
            exit 2
        }
    elif [ -n "${NOTARY_KEY_PATH:-}" ]; then
        [ -f "$NOTARY_KEY_PATH" ] || { echo "notarize-macos: NOTARY_KEY_PATH is not a file" >&2; exit 2; }
        key_file="$NOTARY_KEY_PATH"
    else
        echo "notarize-macos: set NOTARY_KEY_P8 or NOTARY_KEY_PATH (or pass --keychain-profile)" >&2
        exit 2
    fi
fi

# notarytool with the chosen credentials; arguments first, auth last.
notary() {
    if [ -n "$profile" ]; then
        xcrun notarytool "$@" --keychain-profile "$profile"
    else
        xcrun notarytool "$@" --key "$key_file" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID"
    fi
}

json_field() { plutil -extract "$1" raw -o - "$2" 2>/dev/null || true; }

echo "== notarytool submit --wait $(basename "$dmg")"
submit="$work/submit.json"
submit_status=0
notary submit "$dmg" --wait --timeout 40m --output-format json >"$submit" 2>"$work/submit.err" ||
    submit_status=$?
id="$(json_field id "$submit")"
status="$(json_field status "$submit")"
echo "submission ${id:-<none>}: ${status:-<no status>} (notarytool exit $submit_status)"
if [ -z "$id" ]; then
    cat "$submit" "$work/submit.err" >&2
    echo "notarize-macos: the submission did not go through" >&2
    exit 1
fi
if [ "$status" != Accepted ]; then
    json_field message "$submit" >&2
    cat "$work/submit.err" >&2
    echo "== notarytool log $id" >&2
    notary log "$id" >&2 || echo "notarize-macos: couldn't fetch the log" >&2
    echo "notarize-macos: notarization $status" >&2
    exit 1
fi

echo "== stapler staple"
# The ticket can take a moment to reach the CDN stapler reads from.
attempt=1
until xcrun stapler staple "$dmg"; do
    [ "$attempt" -lt 3 ] || { echo "notarize-macos: stapler staple failed $attempt times" >&2; exit 1; }
    attempt=$((attempt + 1))
    echo "notarize-macos: stapling failed; retrying ($attempt/3)" >&2
    sleep 15
done
echo "== stapler validate"
xcrun stapler validate "$dmg"
echo "Notarized and stapled $dmg"
