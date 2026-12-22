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

The exe is signed right after the build, so the .zip and the .msi both carry the
signed exe; then the .msi is signed. Timestamps are SHA-256 from
`timestamp.acs.microsoft.com`. The signing script is `packaging/windows/sign.ps1`.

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
