# ADR-008: Packaging, Release Channels, On-Demand PG Tools & Rollback

- **Status:** Accepted (2026-12-10)
- **Context:** NexQL Desktop targets Linux (AUR, AppImage, `.deb`, Flatpak), macOS (universal `.dmg`), and Windows (`.msi`, `winget`). Bundling `pg_dump`/`pg_restore`/`psql` inflates binary size (+20-30 MB), and code signing costs (~$99/yr Apple + ~$10/mo Windows) should wait until public beta.
- **Decision:**
  1. Ship `nightly`, `beta`, and `stable` channels with staged stable rollouts (10% -> 50% -> 100% over 72h) and a server-side `latest.json` kill switch.
  2. Sign manifests with Ed25519 (offline root key + CI subkey + `next_key` rotation); verify signature + SHA-256 before staging.
  3. Atomic swap with `.boot-pending` sentinel: if first-frame `Workspace` readiness fails or exits non-zero within 5s, automatically restore `previous/<old_version>/` (`nexql-desktop --rollback` also exposed). Suppress self-update when managed by pacman/AUR, apt, Flatpak, Homebrew, or MSI.
  4. **Download `pg_dump`/`pg_restore`/`pg_dumpall`/`psql` on demand** per PostgreSQL major version from official binaries, SHA-256 verified and cached under `~/.local/share/nexql/pg-tools/<major>/`.
  5. Defer Apple/Windows code signing spend until public beta (unsigned private beta first).
- **0.4.0 (2026-12-23):** the signed list is `update.json` with a detached `update.json.sig`, signed on the maintainer's machine instead of by a CI subkey, with a spare key built into the app. Wrong signatures are refused; missing ones are allowed until 1.0. Staged rollouts and the kill switch were never used and their code is gone: returning a release to draft stops it from being offered.
- **Consequences:** Slimmer app installers, flexible multi-version PG tooling, and safe automated rollback.
- **Revisit Trigger / Kill Date:** Revisit code signing spend at Phase 4 entry (before public beta).
