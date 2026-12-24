# Code signing

Release builds sign themselves when the secrets below exist, and stay unsigned
(and green) when they do not. macOS and Windows are switched on separately.
Add the secrets under Settings > Secrets and variables > Actions. Signing only
runs on tag and manual runs, never on pull requests, so forks cannot reach them.

## macOS (Developer ID, notarized)

Needs a paid Apple Developer account.

| Secret | How to get it |
|---|---|
| `MACOS_CERTIFICATE_P12` | In the developer portal, create a "Developer ID Application" certificate. Export it with its private key from Keychain Access as .p12, then `base64 -i cert.p12 \| pbcopy`. |
| `MACOS_CERTIFICATE_PASSWORD` | The password chosen during that export. |
| `MACOS_NOTARY_KEY_P8` | App Store Connect > Users and Access > Integrations > Keys: create a key with the Developer role, download the .p8 once, then `base64 -i AuthKey_XXXX.p8`. |
| `MACOS_NOTARY_KEY_ID` | The key's ID, shown next to it. |
| `MACOS_NOTARY_ISSUER_ID` | The Issuer ID at the top of the same page. |

Signing needs both the certificate and the notary key. The app and the bare
binary in the .tar.gz get the hardened runtime (entitlements in
`packaging/macos/entitlements.plist`, none beyond the runtime). The app is
notarized and stapled first, then packed twice: as `.app.zip`, which in-app
updates use to replace the whole app, and in the .dmg, which is signed,
notarized and stapled as well. The build stops unless `spctl` calls the app
"Notarized Developer ID". The .tar.gz binary is signed but not notarized.
The temporary keychain is deleted at the end, even on failure.

When the first signed release is out, add the repository **variable** (not a
secret) `MACOS_SIGNING_REQUIRED` with the value `true`. From then on a tag
build without the signing secrets fails instead of shipping an unsigned app.

In-app updates check the new app with `codesign --verify --deep --strict`, and
refuse one signed by another team than the installed app. Changing the Apple
team therefore needs one manual install of the .dmg.

## Windows (Azure Trusted Signing)

Needs an Azure subscription with a Trusted Signing account and a certificate
profile (identity validation by Microsoft takes a few days).

| Secret | How to get it |
|---|---|
| `TRUSTED_SIGNING_ENDPOINT` | The regional endpoint of the account, for example `https://eus.codesigning.azure.net`. |
| `TRUSTED_SIGNING_ACCOUNT` | The Trusted Signing account name. |
| `TRUSTED_SIGNING_PROFILE` | The certificate profile name (Public Trust). |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | Register an app in Entra ID, create a client secret, and give it the role "Trusted Signing Certificate Profile Signer" on the account. |

Public trust is limited by country, for organisations and even more for
individuals. Check that yours is listed before paying. Otherwise a certificate
from another authority works too: its key is on a token or in a cloud key
service, whose client has to be installed on the machine that signs.
`sign.ps1` then takes `WINDOWS_CERT_SHA1` (the thumbprint) and
`WINDOWS_TIMESTAMP_URL` instead. The workflow does not set these: add the steps
of your provider and turn on the two signing steps with them.

When the first signed release is out, add the repository **variable**
`WINDOWS_SIGNING_REQUIRED` with the value `true`, as for macOS.

A signature does not end the SmartScreen warning at once. It goes away as the
file is downloaded more, and the count starts again with a new certificate.

The exe is signed right after the build, so the .zip and the .msi both carry the
signed exe; then the .msi is signed. Timestamps are SHA-256 from
`timestamp.acs.microsoft.com`. The signing script is `packaging/windows/sign.ps1`.

## In-app updates (`update.json`)

**Starts with 1.0.0.** Until the app has keys, it checks an update against
`SHA256SUMS.txt` only. That finds a damaged download, not a forged release.
The `publish` job skips the steps below for 0.x tags.

The `publish` job adds `update.json` to the draft: the version, the channel and
the SHA-256 of every file. Its signature is made on the maintainer's own
machine, never in CI, so a stolen GitHub account cannot ship an update that the
app accepts as signed.

Once, before 1.0.0:

1. `scripts/sign-update.sh new-key active-1 active-1.pem`, and the same for
   `spare-1`. Each prints one line.
2. Put both lines in `crates/nexql-desktop/src/update_keys.txt` and commit them.
3. Keep the two private keys in different places, each with a tested backup.

The `publish` job stops when there are fewer than two keys
(`scripts/check-update-keys.sh`): such a version could never update itself.

**For every release from 1.0.0 on, without exception.** Versions with keys do not
install a release that has no `update.json.sig`; they only show it.

1. Download every file of the draft into one folder:
   `gh release download vX.Y.Z --dir release`.
2. `scripts/sign-update.sh sign active-1 active-1.pem release`. It checks each
   file against the list first.
3. `gh release upload vX.Y.Z release/update.json.sig`, then publish the draft.

What the app does:

| People have | A valid signature | A wrong one, or an unknown key | No signature |
|---|---|---|---|
| 0.x, without keys | not looked at | not looked at | installed, checked with `SHA256SUMS.txt` |
| 1.0.0 and later, with keys | installed | refused | shown, not installed |

So keep `SHA256SUMS.txt`, `update.json` and the archive names as they are, for
good. Sign only with a key that the versions people update from have.

Before an update replaces anything, the app also runs the new program with
`--version` and expects `nexql-desktop <version>`. Do not change that line.

If a version turns out not to start, return its release to a draft and publish
a fix with a higher version. People who have it are offered the version before
it after three failed starts (ADR-008).

If the active key is lost or leaked, sign with the spare and ship a version with
a new spare. If both are lost, people have to install the next version by hand.

## Order

Build, sign, package, sign the installer, upload. `SHA256SUMS.txt` is made in
the `publish` job from the downloaded artifacts, so it always covers the signed
files. Nothing else in the workflows signs or lists hashes.

## Checking a signed build

- macOS: `codesign --verify --deep --strict --verbose=2 "/Applications/NexQL Desktop.app"`,
  `spctl --assess --type execute -vv "/Applications/NexQL Desktop.app"` (should say
  "Notarized Developer ID"), and `xcrun stapler validate NexQL-*.dmg`.
- Windows: `signtool verify /pa /v nexql-desktop-windows-x86_64.msi`, or right-click
  the file > Properties > Digital Signatures.
