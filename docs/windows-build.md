# Building NexQL Desktop for Windows

## Easiest: CI

Push a `v*` tag or run the *Release* workflow. The `windows-2022` job builds
`nexql-desktop-windows-x86_64.zip` natively, including the shaders.

## On Windows

Rust (MSVC target), Visual Studio Build Tools (C++ workload) and LLVM
(`LIBCLANG_PATH`), then `make build-windows` (or the `cargo build` line in the
Makefile).

## Cross-compiling from Linux (cargo-xwin)

GPUI's Windows renderer embeds HLSL shaders compiled with `fxc.exe`, which only
runs on Windows, so a release cross-build needs the compiled `*.cso` files from
one Windows build:

1. Download the `windows-shaders-cso` artifact from a Release workflow run, or build once on Windows and copy the 16 files
   `{quad,opaque_quad,shadow,path_tile,underline,monochrome_sprite,subpixel_sprite,polychrome_sprite}_{vs,ps}.cso`
   from `target/release/build/gpui_renderer_d3d11-*/out/`.
2. Put them in a folder and build:

```bash
cargo install --locked cargo-xwin   # also needs clang + lld
GPUI_SHADERS_DIR=/path/to/cso make build-windows
```

The `.cso` files only change when GPUI's `shaders.hlsl` changes (i.e. when the
`gpui_renderer_d3d11` version changes), so they can be kept and reused.

A debug cross-build (`cargo xwin build -p nexql-desktop --target x86_64-pc-windows-msvc`)
works without them but uses empty placeholder shaders: the exe cannot render.
