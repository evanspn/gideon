# Signing and notarizing the macOS app

The release workflow (`.github/workflows/release.yml`, `macos` job) signs
`gideon.app` and its `.dmg` with a **Developer ID Application** certificate,
notarizes the `.dmg` with Apple and staples the ticket to it, so a downloaded
release opens without a Gatekeeper warning. It does this only when the
`MACOS_CERT_P12` secret exists; without it the job builds an ad-hoc signed
`.dmg` exactly as before and logs the notice
`unsigned build: MACOS_CERT_P12 not set`.

This page is the one-time setup. It needs a paid Apple Developer Program
membership, and the certificate step needs the team's **Account Holder**.
Placeholders: `NAME` is the name on the developer account, `TEAMID` the
10-character team ID, `KEYID` the API key's ID and `ISSUER-UUID` its issuer
ID.

## What the pipeline does

| Step | Where |
| --- | --- |
| Import the .p12 into a temporary keychain (random password, deleted in an `if: always()` step) | `release.yml`, "Import the Developer ID certificate" |
| Sign the binary, then the bundle, with `--options runtime --timestamp` (no `--deep`, no entitlements); sign the `.dmg` | `scripts/package-macos.sh` with `MACOS_SIGN_IDENTITY` |
| `notarytool submit --wait`, print Apple's log on rejection, `stapler staple` + `stapler validate` | `scripts/notarize-macos.sh` |
| Require `stapler validate`, `spctl -t open` on the .dmg, hardened runtime and `spctl -t exec` = `source=Notarized Developer ID` on the app | `ci/desktop-smoke.sh --expect-notarized` |

No entitlements file: gideon is a plain winit/softbuffer app that uses the
network, links only system libraries and has no JIT (Aidoku sources run in
the `wasmi` interpreter), and the hardened runtime build passes the full
smoke test (headless frame, every e2e script, an `open` launch) without
any. Add one only if a future change needs it,
and pass it with `--entitlements` on the bundle signature.

Secrets reach the release workflow only on pushes to `main` and manual
runs. It has no `pull_request` trigger, and CI's PR `desktop` job is
ad-hoc only and uses no secrets, so pull requests (including from forks)
never see them.

## 1. Create the Developer ID Application certificate (no Xcode)

1. **Certificate signing request.** Open Keychain Access (on macOS 15 and
   later it is in `/System/Library/CoreServices/Applications/`). Menu
   **Keychain Access > Certificate Assistant > Request a Certificate From a
   Certificate Authority…**. Enter your email address and a common name
   (e.g. `gideon Developer ID`), leave CA Email empty, choose **Saved to
   disk**, and save `CertificateSigningRequest.certSigningRequest`. The
   private key is created in your login keychain at this point.
2. **Request the certificate.** Sign in at
   <https://developer.apple.com/account>, open **Certificates, IDs &
   Profiles > Certificates**, click **+**, under **Software** select
   **Developer ID** and Continue, pick **Developer ID Application**, then
   **Choose File** to upload the CSR, Continue, and **Download** the `.cer`.
   Only the team's Account Holder can create Developer ID certificates.
3. **Install it.** Double-click the `.cer`; it lands in the login keychain
   next to its private key. Check:

   ```sh
   security find-identity -v -p codesigning
   #   1) 0123ABCD... "Developer ID Application: NAME (TEAMID)"
   ```

   If it shows as not trusted, install Apple's "Developer ID - G2"
   intermediate from <https://www.apple.com/certificateauthority/>.

## 2. Export the .p12

In Keychain Access, **login > My Certificates**, expand **Developer ID
Application: NAME (TEAMID)** to check the private key is under it,
right-click the certificate > **Export…**, format **Personal Information
Exchange (.p12)**, save as `developer-id.p12` and set a strong export
password (this becomes `MACOS_CERT_PASSWORD`). Keep the .p12 and its
password in a password manager: it is the only copy of the key outside this
Mac.

## 3. Create the App Store Connect API key

1. <https://appstoreconnect.apple.com> > **Users and Access >
   Integrations > App Store Connect API**. The first time, the Account
   Holder has to click **Request Access**.
2. Under **Team Keys**, click **+** (Generate API Key), name it
   (e.g. `gideon notarization`), Access **Developer**, Generate.
3. **Download** `AuthKey_KEYID.p8`. Apple lets you download it only once.
4. Note the **Key ID** (in the key's row) and the **Issuer ID** (the UUID
   above the table).

## 4. Set the GitHub secrets

From a clone of the repo, with `gh` signed in as a repo admin. The values
come from files or a hidden prompt, never the command line, so they don't
end up in shell history.

```sh
# The .p12 as one line of base64.
base64 -i developer-id.p12 | gh secret set MACOS_CERT_P12
# The .p12 export password, the API key ID and the issuer ID: gh prompts
# for each value (input hidden) when no --body is given.
gh secret set MACOS_CERT_PASSWORD
gh secret set NOTARY_KEY_ID
gh secret set NOTARY_ISSUER_ID
# The .p8 key file as is (PEM text).
gh secret set NOTARY_KEY_P8 < AuthKey_KEYID.p8
gh secret list
```

| Secret | Format |
| --- | --- |
| `MACOS_CERT_P12` | base64 of the exported `.p12` (certificate + private key) |
| `MACOS_CERT_PASSWORD` | the `.p12` export password |
| `NOTARY_KEY_P8` | contents of `AuthKey_KEYID.p8` (PEM; base64 of it also works) |
| `NOTARY_KEY_ID` | the API key ID, e.g. `ABCDE12345` |
| `NOTARY_ISSUER_ID` | the issuer UUID |

`MACOS_CERT_P12` switches signing on. If it is set and any of the other four
is missing, the release fails with an error naming them rather than shipping
a signed but un-notarized `.dmg` (Gatekeeper would still block it). The next
release after the secrets are in is signed; to get one without waiting for a
merge, run the Release workflow from the Actions tab.

Delete the local `developer-id.p12` and `AuthKey_KEYID.p8` copies once they
are in the secrets and your password manager.

## 5. Sign and notarize locally

`scripts/package-macos.sh` takes the identity's name or SHA-1 hash:

```sh
export MACOS_SIGN_IDENTITY="Developer ID Application: NAME (TEAMID)"
scripts/package-macos.sh            # or: scripts/package-macos.sh --identity "..."
```

For notarizing from your Mac, store the API key in the keychain once:

```sh
xcrun notarytool store-credentials gideon-notary \
    --key path/to/AuthKey_KEYID.p8 --key-id KEYID --issuer ISSUER-UUID
```

then:

```sh
scripts/notarize-macos.sh --keychain-profile gideon-notary dist/gideon-desktop-macos-arm64.dmg
ci/desktop-smoke.sh dist/gideon-desktop-macos-arm64.dmg --expect-notarized
```

`scripts/notarize-macos.sh` also reads `NOTARY_KEY_PATH` (or
`NOTARY_KEY_P8`), `NOTARY_KEY_ID` and `NOTARY_ISSUER_ID` from the
environment, as CI does. `notarytool` and `stapler` come with the Xcode
Command Line Tools (`xcode-select --install`).

## Troubleshooting and renewal

- **Rejected notarization:** the job log has Apple's JSON log for the
  submission (`notarytool log`), listing each issue and file.
- **`no valid 'Developer ID Application' identity`:** the .p12 holds the
  certificate without its private key, or a different certificate type.
  Export again from **My Certificates** with the key included.
- **Renewal:** a Developer ID Application certificate is valid for five
  years. Create a new one (steps 1–2) and replace `MACOS_CERT_P12` and
  `MACOS_CERT_PASSWORD`. Apps signed before expiry keep working thanks to
  the secure timestamp.
- **Revoking the API key** (App Store Connect) only stops new
  notarizations; already stapled releases stay valid.
