PG_CONTAINER ?= nexql-test-pg
PG_IMAGE ?= postgres:17
PG_PORT ?= 55439
WIN_TARGET ?= x86_64-pc-windows-msvc
NEXQL_TEST_PG_URL ?= postgres://postgres@127.0.0.1:$(PG_PORT)/postgres?sslmode=disable

.PHONY: help build build-release run run-debug doctor diagnostics smoke gpu-info \
	dev-mcp fmt fmt-check clippy test check agent-check pg-up pg-down test-live test-ssh test-all package-appdir build-windows package-windows clean-ci

help:
	@echo "NexQL Desktop targets:"
	@echo "  build          Debug build (nexql-desktop)"
	@echo "  build-release  Release build (nexql-desktop)"
	@echo "  run            Run release GUI"
	@echo "  run-debug      Run debug GUI"
	@echo "  doctor         Run CLI diagnostics (--doctor)"
	@echo "  diagnostics    Write sanitized diagnostics JSON bundle (--diagnostics-bundle)"
	@echo "  smoke          Verify first frame & exit (--smoke-exit-after-first-frame)"
	@echo "  gpu-info       Print GPU & Wayland Vulkan info (--gpu-info)"
	@echo "  fmt            Format workspace with rustfmt"
	@echo "  fmt-check      Check formatting without editing"
	@echo "  clippy         Lint workspace with -D warnings"
	@echo "  dev-mcp        Check the workspace against the sibling ../mcp checkout"
	@echo "  test           Run unit tests (cargo test --workspace)"
	@echo "  check          Run fmt-check + clippy + test"
	@echo "  agent-check    Fresh test database, then fmt + quiet clippy + tests"
	@echo "  pg-up          Start disposable Docker Postgres ($(PG_IMAGE) on 127.0.0.1:$(PG_PORT))"
	@echo "  pg-down        Stop and remove disposable Postgres container"
	@echo "  test-live      Run workspace tests against NEXQL_TEST_PG_URL"
	@echo "  test-ssh       Run SSH tunnel integration test (./scripts/test-ssh.sh)"
	@echo "  test-all       Run check + test-live + test-ssh"
	@echo "  package-appdir Assemble Linux AppDir / AppImage under target/"
	@echo "  build-windows  Release build for $(WIN_TARGET); native on Windows, cargo-xwin elsewhere"
	@echo "  package-windows Zip the Windows exe to nexql-desktop-windows-x86_64.zip"
	@echo "  clean-ci       Remove target/ci artifacts"

build:
	cargo build -p nexql-desktop

build-release:
	cargo build --release -p nexql-desktop

run:
	cargo run --release -p nexql-desktop

run-debug:
	cargo run -p nexql-desktop

doctor:
	cargo run --release -p nexql-desktop -- --doctor

diagnostics:
	cargo run --release -p nexql-desktop -- --diagnostics-bundle

smoke:
	cargo run --release -p nexql-desktop -- --smoke-exit-after-first-frame

gpu-info:
	cargo run --release -p nexql-desktop -- --gpu-info

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

test:
	cargo test --workspace

check: fmt-check clippy test

# One command for the whole gate. It formats in place, empties the disposable
# test database, and always uses it, whatever NEXQL_TEST_PG_URL says.
agent-check: pg-up
	@docker exec $(PG_CONTAINER) psql -U postgres -q -v ON_ERROR_STOP=1 -c 'SET client_min_messages = warning; DROP SCHEMA public CASCADE; CREATE SCHEMA public; DROP SCHEMA IF EXISTS billing CASCADE;'
	cargo fmt --all
	cargo clippy -q --workspace --all-targets -- -D warnings
	NEXQL_TEST_PG_URL='postgres://postgres@127.0.0.1:$(PG_PORT)/postgres?sslmode=disable' cargo test -q --workspace

pg-up:
	@if [ -z "$$(docker ps -q -f name=^/$(PG_CONTAINER)$$)" ]; then \
		docker rm -f $(PG_CONTAINER) >/dev/null 2>&1 || true; \
		docker run --rm -d --name $(PG_CONTAINER) -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:$(PG_PORT):5432 $(PG_IMAGE); \
	fi
	@until docker exec $(PG_CONTAINER) pg_isready -U postgres >/dev/null 2>&1; do \
		sleep 0.5; \
	done
	@echo "PostgreSQL ready at $(NEXQL_TEST_PG_URL)"

pg-down:
	@docker rm -f $(PG_CONTAINER) >/dev/null 2>&1 || true

# Checks the workspace against the sibling ../mcp checkout, then puts the lock
# file back: the committed one names the pinned mcp commit.
dev-mcp:
	@cp Cargo.lock target/Cargo.lock.pinned
	@cargo --config dev/sibling-mcp.toml check --workspace --all-targets; code=$$?; \
		mv target/Cargo.lock.pinned Cargo.lock; exit $$code

test-live:
	NEXQL_TEST_PG_URL='$(NEXQL_TEST_PG_URL)' cargo test --workspace -- --nocapture

test-ssh:
	NEXQL_TEST_PG_URL='$(NEXQL_TEST_PG_URL)' ./scripts/test-ssh.sh

test-all: check test-live test-ssh

package-appdir: build-release
	./packaging/linux/build-appimage.sh

# On Windows this builds natively (MSVC + LLVM). Elsewhere it cross-compiles
# with cargo-xwin (cargo install cargo-xwin; needs clang + lld on PATH). The
# first run downloads the Windows SDK, which asks you to accept Microsoft's
# licence. clang >= 21 turns a pointer-type mismatch in pg_query's C into an
# error, so CL (read by clang-cl) silences it. GPUI's release shaders need
# fxc.exe, which only runs on Windows: cross-builds take the compiled *.cso
# files from a Windows build via GPUI_SHADERS_DIR (see docs/windows-build.md).
build-windows:
	rustup target add $(WIN_TARGET)
ifeq ($(OS),Windows_NT)
	cargo build --release --locked -p nexql-desktop --target $(WIN_TARGET)
else
	@[ -n "$$GPUI_SHADERS_DIR" ] || { echo "GPUI_SHADERS_DIR is not set: release shaders need fxc.exe (Windows only). Point it at the *.cso files from a Windows build; see docs/windows-build.md"; exit 1; }
	@command -v cargo-xwin >/dev/null || { echo "cargo-xwin not found: cargo install --locked cargo-xwin (also needs clang and lld)"; exit 1; }
	CL='-Wno-incompatible-pointer-types' cargo xwin build --release --locked -p nexql-desktop --target $(WIN_TARGET)
endif

package-windows: build-windows
ifeq ($(OS),Windows_NT)
	powershell -NoProfile -Command "Compress-Archive -Path target/$(WIN_TARGET)/release/nexql-desktop.exe -DestinationPath nexql-desktop-windows-x86_64.zip -Force"
else
	cd target/$(WIN_TARGET)/release && zip -j ../../../nexql-desktop-windows-x86_64.zip nexql-desktop.exe
endif

clean-ci:
	rm -rf target/ci
