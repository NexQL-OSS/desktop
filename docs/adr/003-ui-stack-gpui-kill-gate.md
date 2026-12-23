# ADR-003: UI Stack — GPUI + `gpui-kit` (with Phase 0 Kill Gate)

- **Status:** Proposed / Pending Phase 0 Live Verification (2026-12-10)
- **Context:** Replacing pgAdmin 4 demands <300 ms cold start, <100 MB idle RAM, 120fps scrolling on 100k+ row result grids, split-tree keyboard-first tiling, and crisp typography. Verified crates.io versions as of 2026-12-10: `gpui = "0.3.0"` (standalone upstream Zed crate, Apache-2.0) and `gpui-kit = "0.13.0"` (`gpui-component = "0.13.0"`, Apache-2.0), where `gpui-kit 0.13.0` bundles `gpui-pre = "=0.3.16"` (`zed@344bcda` snapshot using `gpui_wgpu` on Linux) plus `DockArea`, `DataTable`, and `InputState` with `tree-sitter-sequel = "0.3.8"`.
- **Decision:** Adopt `gpui-kit = "0.13.0"` as the primary UI stack behind UI-agnostic core crates, subject to the Phase 0 Kill Criteria:
  1. `gpui-kit` + `pg_query 6.1` + `nexql-conn` must compile cleanly together.
  2. Live Wayland/Hyprland (hybrid Intel iGPU + NVIDIA GTX 1660 Ti @ 4K) must render without init panics or visible stutter.
  3. Basic keyboard/IME input (`fcitx5`) and 100k-row virtualized grid must sustain >=90 fps.
- **0.4.0 (2026-12-23):** on `gpui-kit` 1.1 and the released `gpui` 0.3.
- **Consequences:** Native zero-IPC speed and full IDE ergonomics; requires rebuilding TS webview visualizations (ERD, FlameGraph, Charts) in Rust and tracking `gpui-kit` migration to upstream `gpui 0.3.0+`.
- **Revisit Trigger / Kill Date:** Day 5 of Phase 0 (2026-12-15) and end of Phase 2. If >20% of engineering time goes to GPUI framework workarounds or any kill criterion fails, switch UI shell to **Tauri v2** over the identical UI-agnostic Rust core.
