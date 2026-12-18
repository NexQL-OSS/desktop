---
name: release
description: >-
  Cut a NexQL Desktop release — pick the semver bump from the features and fixes
  since the last tag, bump Cargo.toml, tag, and let CI build the binaries and
  installers (Linux/macOS/Windows), then verify the assets and publish the draft
  GitHub Release. Use to release, bump the version, tag, or ship the desktop app.
disable-model-invocation: true
---

# Release NexQL Desktop

`$ARGUMENTS` may be `patch`, `minor`, `major`, or an explicit `X.Y.Z`. If empty, compute the bump (step 2) and confirm it.

Never add a Claude credit to commits, tags, or release notes. No `Co-Authored-By`, no "generated with" line. The user is the sole author.

Commit, tag, push, and publishing the draft each need the user's yes. Ask once per action, with the exact version.

## What a release is

A `v*` tag push runs `.github/workflows/release.yml`:

| Output | Where |
|--------|-------|
| 6 portable archives (`nexql-desktop-linux-{x86_64,aarch64}.tar.gz`, `-macos-{arm64,x86_64}.tar.gz`, `-windows-{x86_64,arm64}.zip`) | Release assets |
| Installers: AppImage + `.deb` (x2 arch), `.dmg` (x2), `.msi` (x2) | Release assets |
| `SHA256SUMS.txt` | Release assets |
| GitHub Release | **Created as a draft** with generated notes |

`windows-arm64` is `experimental`: it may be missing without failing the run.

The version lives in `Cargo.toml` `[workspace.package] version`. There is no CHANGELOG file.

## Steps

### 1. Preflight

```bash
git status --short && git branch --show-current     # clean, on main
git fetch --tags && git tag -l 'v*' --sort=-v:refname | head -3
grep -m1 '^version' Cargo.toml
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

Do not run anything that could crash the live compositor (`make run`, `smoke`) unprompted.

### 2. Choose the bump

```bash
.claude/skills/release/suggest-bump.sh
```

It buckets commits since the last tag and suggests the level:

| Since last tag | Bump (0.x → one level lower) |
|----------------|------------------------------|
| any breaking change (`!:` / `BREAKING CHANGE`) | major (0.x: minor) |
| 1+ features | minor (0.x: patch; 3+ features: minor) |
| fixes only | patch |
| docs/chore/ci only | no release |

Read the `other` bucket and move commits by hand. Many commits here are not conventional. Show the user the counts and the proposed version, and wait for confirmation. An explicit `$ARGUMENTS` wins.

### 3. Bump files

1. `Cargo.toml`: `[workspace.package] version = "X.Y.Z"`.
2. `cargo check --workspace` so `Cargo.lock` picks up the version.
3. Check the pin: the `tag = "vA.B.C"` on the `nexql-*` git deps in `Cargo.toml` **must equal** `ref:` of the `nexql-oss/mcp` checkout in `.github/workflows/release.yml` (and `ci.yml`). If they differ, fix before tagging.

### 4. Commit and tag (ask first)

```bash
git add Cargo.toml Cargo.lock .github/workflows
git commit -m "chore(release): X.Y.Z"
git tag -a "vX.Y.Z" -m "vX.Y.Z"
git push origin main && git push origin "vX.Y.Z"
```

Tag is `v` + version, exactly once: never `vv`.

### 5. Watch the build

```bash
gh run list --workflow=Release --limit 3
gh run watch <run-id> --exit-status
gh run view <run-id> --log-failed      # on failure
```

A run takes ~20–40 min. If a job fails: fix on `main`, then move the tag (`git tag -d`, `git push origin :refs/tags/vX.Y.Z`, retag, push). A re-run of a failed job keeps the old commit. Stop after 3 attempts and report.

### 6. Verify assets, then publish

```bash
gh release view "vX.Y.Z" --json isDraft,assets --jq '{draft:.isDraft, n:(.assets|length), names:[.assets[].name]}'
```

Expect the archives, installers, and `SHA256SUMS.txt` above. Optionally replace the generated notes with a Features / Fixes summary from step 2 (`gh release edit vX.Y.Z --notes-file <file>`).

Then, after the user confirms: `gh release edit "vX.Y.Z" --draft=false` (add `--latest`).

### 7. Report

Tag, run URL, asset count, release URL. Mention any missing experimental asset.
