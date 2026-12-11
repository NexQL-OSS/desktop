PG_CONTAINER ?= nexql-test-pg
PG_IMAGE ?= postgres:17
PG_PORT ?= 55439
NEXQL_TEST_PG_URL ?= postgres://postgres@127.0.0.1:$(PG_PORT)/postgres?sslmode=disable

.PHONY: help build build-release run run-debug doctor diagnostics smoke gpu-info \
	fmt fmt-check clippy test check pg-up pg-down test-live test-ssh test-all package-appdir clean-ci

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
	@echo "  test           Run unit tests (cargo test --workspace)"
	@echo "  check          Run fmt-check + clippy + test"
	@echo "  pg-up          Start disposable Docker Postgres ($(PG_IMAGE) on 127.0.0.1:$(PG_PORT))"
	@echo "  pg-down        Stop and remove disposable Postgres container"
	@echo "  test-live      Run workspace tests against NEXQL_TEST_PG_URL"
	@echo "  test-ssh       Run SSH tunnel integration test (./scripts/test-ssh.sh)"
	@echo "  test-all       Run check + test-live + test-ssh"
	@echo "  package-appdir Assemble Linux AppDir / AppImage under target/"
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

test-live:
	NEXQL_TEST_PG_URL='$(NEXQL_TEST_PG_URL)' cargo test --workspace -- --nocapture

test-ssh:
	NEXQL_TEST_PG_URL='$(NEXQL_TEST_PG_URL)' ./scripts/test-ssh.sh

test-all: check test-live test-ssh

package-appdir: build-release
	./packaging/linux/build-appimage.sh

clean-ci:
	rm -rf target/ci
