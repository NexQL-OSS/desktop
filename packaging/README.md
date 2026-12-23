# Packaging

Installers (AppImage, .deb, .dmg, .msi) are built by `.github/workflows/release.yml`
from the scripts in `linux/`, `macos/` and `windows/`. This folder also holds the
manifests for package managers. **Nothing here is published for you**: each
section lists the commands you run, and the accounts you need.

| Channel | Files | Built from | Status |
|---|---|---|---|
| Homebrew cask | `homebrew/nexql-desktop.rb` | `nexql-desktop-macos-{arm64,x86_64}.dmg` | Needs a tap repo |
| winget | `winget/NexQL-OSS.NexQLDesktop/<version>/` | `nexql-desktop-windows-{x86_64,arm64}.msi` | Needs a PR to `microsoft/winget-pkgs` |
| Flatpak | `flatpak/dev.nexql.desktop.yml`, `.metainfo.xml` | `nexql-desktop-linux-{x86_64,aarch64}.tar.gz` | Test locally; Flathub review is separate |
| AUR (binary) | `aur/nexql-desktop-bin/PKGBUILD` | the same tarballs | Recommended |
| AUR (source) | `linux/PKGBUILD` | git tag of desktop, commit of vsc-themes | Clones two repos, slow |

## Every release

Run once the release is published (not a draft) and its assets are public:

```bash
packaging/update-manifests.sh 0.2.1
git diff -- packaging
```

The script downloads the assets, checks each against `SHA256SUMS.txt`, and
rewrites version and hashes in every manifest. It copies the newest winget
folder to the new version. Set `RELEASE_DATE=YYYY-MM-DD` to override the date
(default: today, UTC). It publishes nothing. Commit the result yourself.

## Open items before the first publish

- **Publisher and ids (TODO).** `NexQL-OSS.NexQLDesktop` (winget), `dev.nexql.desktop`
  (Flatpak, taken from the app's own id and the macOS bundle id), the AUR
  maintainer line, and the developer name in the metainfo are guesses from the
  repo name. Confirm them.
- **Signing.** The beta is not signed (`docs/code-signing.md`). Homebrew has said
  it will stop accepting casks that fail Gatekeeper (TODO: check its current
  policy), and winget users see SmartScreen. Ship signed builds first.
- **Licence files** are `LICENSE-APACHE` and `LICENSE-GPL` in the repo root. The
  built program contains GPL-3.0-only crates (`nexql-*` from nexql-oss/mcp), so
  confirm the `license` fields of the manifests before the first submission.
- **Release tag.** `v0.2.1` is not among the local tags. The manifests assume the
  tag exists and the release is public.

## Homebrew cask

Needs: a GitHub repo `NexQL-OSS/homebrew-tap` (no secrets).

```bash
git clone git@github.com:NexQL-OSS/homebrew-tap.git
mkdir -p homebrew-tap/Casks
cp packaging/homebrew/nexql-desktop.rb homebrew-tap/Casks/
cd homebrew-tap
brew tap NexQL-OSS/tap "$PWD"
brew audit --cask --online --strict NexQL-OSS/tap/nexql-desktop
brew install --cask NexQL-OSS/tap/nexql-desktop
git add Casks && git commit -m "nexql-desktop 0.2.1" && git push
```

Users: `brew install --cask NexQL-OSS/tap/nexql-desktop`. The app does not replace a
copy that Homebrew owns (`updater.rs`), so users upgrade with `brew upgrade`.
`brew uninstall --zap` removes only what belongs to the desktop app;
`~/.config/nexql/config.toml` and the schema index are shared with `nexql-mcp`
and the VS Code extension and stay. The paths under `~/Library` are unverified:
run the app once and check what macOS made there.

## winget

Needs: a GitHub account to fork `microsoft/winget-pkgs`. The installer is the
MSI built by WiX (`InstallerType: wix`), installed per machine.

```powershell
winget validate --manifest packaging\winget\NexQL-OSS.NexQLDesktop\0.2.1
winget settings --enable LocalManifestFiles
winget install --manifest packaging\winget\NexQL-OSS.NexQLDesktop\0.2.1   # test in a VM or Sandbox
```

Then submit, either with `wingetcreate submit <folder>` (needs a GitHub token)
or by hand: copy the folder to `manifests/n/NexQL-OSS/NexQLDesktop/0.2.1/` in
your fork and open a PR. The PR bot runs the validation pipeline. The
ProductCode is left out because WiX generates a new one per build.

## Flatpak

Needs: `flatpak` and `flatpak-builder`; for Flathub, a PR to `flathub/flathub`
(new-app request) and control of the domain behind the app id.

```bash
flatpak install flathub org.freedesktop.Platform//25.08 org.freedesktop.Sdk//25.08
flatpak-builder --user --install --force-clean build-dir packaging/flatpak/dev.nexql.desktop.yml
flatpak run dev.nexql.desktop
flatpak run --command=appstreamcli org.flatpak.Builder validate packaging/flatpak/dev.nexql.desktop.metainfo.xml
```

Why each permission is there:

| Permission | Reason |
|---|---|
| `--share=network` | PostgreSQL servers, SSH jump hosts, AI providers, update checks |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc` | Window. X11 only when there is no Wayland session. ipc is for X11 shared memory |
| `--device=dri` | GPUI renders with wgpu on Vulkan |
| `--talk-name=org.freedesktop.secrets` | Passwords are stored in the OS keyring |
| `--socket=ssh-auth` | SSH tunnels read the agent from `SSH_AUTH_SOCK` |
| `--filesystem=~/.config/nexql`, `~/.local/share/nexql` | Shared profiles and schema index (ADR-006) |
| `--filesystem=xdg-run/nexql` | MCP attach socket for host AI tools |
| no `--filesystem=home` | `.pgsql`, `.sql` and exports go through the file chooser portal |

Unverified, test before Flathub:

- Flatpak points `XDG_CONFIG_HOME` and `XDG_DATA_HOME` into `~/.var/app/dev.nexql.desktop/`.
  Whether `nexql-conn` follows those variables (then the `~/.config/nexql` grant
  does nothing and the sandbox keeps a private config) is decided in the `mcp`
  repo, not here.
- The hub socket path (`xdg-run/nexql`) is a guess.
- `psql`, `pg_dump` and `pg_restore` are not in the sandbox. Use the in-app
  client-tools download (`pg_tools_fetch.rs`) or add a PostgreSQL extension.
- Flathub prefers apps built from source. A binary tarball source is accepted
  only case by case, so expect questions in review. A source build needs
  `flatpak-cargo-generator` and the vsc-themes checkout (see `linux/PKGBUILD`).
- The screenshot URL in the metainfo points to a PNG that does not exist yet
  (`docs/images/workbench.webp` is WebP; Flathub wants PNG or JPEG).
- The runtime version `25.08` is from memory.

## AUR

Needs: an AUR account with your SSH public key added, and `base-devel` plus
`pacman-contrib` (for `updpkgsums`) on Arch.

`aur/nexql-desktop-bin` (recommended) repackages the release tarball.
`linux/PKGBUILD` builds from source. That needs the theme source as a sibling
(`../vsc-themes`, see `release.yml`), so it clones two repos.

For each package (`nexql-desktop-bin` shown):

```bash
cd packaging/aur/nexql-desktop-bin
makepkg --printsrcinfo > .SRCINFO      # regenerate after every PKGBUILD change
makepkg -si                             # test build and install
namcap PKGBUILD

# first publish (creates the AUR repo):
git clone ssh://aur@aur.archlinux.org/nexql-desktop-bin.git /tmp/aur-nexql-bin
cp PKGBUILD .SRCINFO /tmp/aur-nexql-bin/
cd /tmp/aur-nexql-bin && git add PKGBUILD .SRCINFO && git commit -m "0.2.1" && git push
```

For the source package, copy `packaging/linux/PKGBUILD` and generate `.SRCINFO`
the same way. The AUR repo holds only `PKGBUILD`, `.SRCINFO` and patches.

## Optional CI job (not added)

A workflow `packaging.yml` on `release: published` could run
`update-manifests.sh ${tag#v}` and open a PR with the diff
(`peter-evans/create-pull-request`). Pushing to the tap needs a fine-grained
PAT (`HOMEBREW_TAP_TOKEN`) with contents write on the tap repo. winget can use
`vedantmgoyal9/winget-releaser` with a classic PAT (`WINGET_TOKEN`, scope
`public_repo`) from an account that owns a `winget-pkgs` fork. AUR can use
`KSXGitHub/github-actions-deploy-aur` with a deploy key
(`AUR_SSH_PRIVATE_KEY`). After acceptance, Flathub updates come as a PR to the
app's `flathub/dev.nexql.desktop` repo. Keep these jobs apart from
`release.yml`, so a failed submission cannot fail a release.
