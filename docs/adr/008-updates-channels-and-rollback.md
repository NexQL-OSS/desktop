# ADR-008: Packaging, Release Channels, On-Demand PG Tools & Rollback

- **Status:** Accepted (2026-12-10)
- **Context:** NexQL Desktop targets Linux (AUR, AppImage, `.deb`, Flatpak), macOS (universal `.dmg`), and Windows (`.msi`, `winget`). Bundling `pg_dump`/`pg_restore`/`psql` inflates binary size (+20-30 MB), and code signing costs (~$99/yr Apple + ~$10/mo Windows) should wait until public beta.
- **Decision:**
  1. Ship `nightly`, `beta`, and `stable` channels with staged stable rollouts (10% -> 50% -> 100% over 72h) and a server-side `latest.json` kill switch.
  2. Sign manifests with Ed25519 (offline root key + CI subkey + `next_key` rotation); verify signature + SHA-256 before staging.
  3. Atomic swap with `.boot-pending` sentinel: if first-frame `Workspace` readiness fails or exits non-zero within 5s, automatically restore `previous/<old_version>/` (`nexql-desktop --rollback` also exposed). Suppress self-update when managed by pacman/AUR, apt, Flatpak, Homebrew, or MSI.
  4. **Download `pg_dump`/`pg_restore`/`pg_dumpall`/`psql` on demand** per PostgreSQL major version from official binaries, SHA-256 verified and cached under `~/.local/share/nexql/pg-tools/<major>/`.
  5. Defer Apple/Windows code signing spend until public beta (unsigned private beta first).
- **Signed list, from 1.0.0:** 0.3.0 has the code but no keys, and checks `SHA256SUMS.txt` like 0.2. The signed list is `update.json` with a detached `update.json.sig`, signed on the maintainer's machine instead of by a CI subkey, with a spare key built into the app. A build with keys refuses wrong and missing signatures. Staged rollouts and the kill switch were never used and their code is gone: returning a release to draft stops it from being offered.
- **0.3.0, installing and going back:** this replaces decisions 1 to 3 where they differ.
  - *Signature:* in a build with keys, a release without a valid `update.json.sig` is shown but not installed. The new program is always run with `--version` before it replaces anything, so one that cannot be loaded here (a missing system library, the wrong processor) is refused.
  - *Way back:* decision 3 was never built; until 0.3 the replaced program was deleted at the next start. It now stays beside the new one (`<program>.old`, or a hidden `.app` on macOS) until the new one has been open for 30 seconds or was closed normally. `.boot-pending` counts starts that got to neither. After three in a row the next start asks, with a dialog of the operating system because the app's own window may be what fails, and swaps the two. Where no dialog can be shown it goes back without asking. The version that failed is kept in `update-history.json` and is not offered again; the next one is.
  - *Limits:* only installs that update themselves have a kept version. A package manager's own history does this for the others. If the older version is 0.2, it does not read `update-history.json` and offers the failed version again.
  - *Test:* `scripts/test-rollback.sh`, with a build that crashes, on every platform of the QA matrix.
- **Consequences:** Slimmer app installers, flexible multi-version PG tooling, and safe automated rollback.
- **Revisit Trigger / Kill Date:** Revisit code signing spend at Phase 4 entry (before public beta).
