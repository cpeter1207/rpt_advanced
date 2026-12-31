.DEFAULT_GOAL := all
PACKAGE := rpt-advanced-api
PACKAGE_VERSION ?= 0.1.0-alpha3
SOURCE := $(PACKAGE)-$(PACKAGE_VERSION)
MULTIARCH := $(shell dpkg-architecture -qDEB_HOST_MULTIARCH)
CARGO_TARGET_DIR ?= $(CURDIR)/target
export CARGO_TARGET_DIR
export RUSTFLAGS ?= -Dwarnings
export RUSTDOCFLAGS ?= -Dwarnings
export RUST_TEST_THREADS := 1
export PYTHONDONTWRITEBYTECODE := 1
COVERAGE_TOOLCHAIN ?= nightly-2025-06-24

.PHONY: all quality lint static-analysis docs test coverage install install-check platform-verify debian-package-check dist clean
all:
	cargo build --locked --release -p $(PACKAGE)

quality: lint static-analysis docs

lint:
	cargo fmt --all -- --check
	ruff check tests
	ruff format --check tests
	shellcheck tests/*.sh
	python3 tests/test_coverage_export.py

static-analysis:
	cargo clippy --workspace --locked --all-targets -- -D warnings

docs:
	mkdir -p build
	doxygen Doxyfile
	cargo doc --workspace --no-deps --locked

test:
	cargo test --locked --workspace --all-targets --no-fail-fast

coverage:
	mkdir -p build/coverage
	set -eu; export RUSTUP_TOOLCHAIN=$(COVERAGE_TOOLCHAIN); \
		export CARGO_TARGET_DIR="$(abspath $(CARGO_TARGET_DIR))/llvm-cov-target"; \
		eval "$$(cargo llvm-cov show-env --branch --export-prefix)"; \
		cargo llvm-cov clean --workspace; \
		cargo test --locked --workspace --all-targets --no-fail-fast; \
		python3 tests/export_rust_coverage.py cargo llvm-cov report \
		  --ignore-filename-regex '(/tests[/.]|_tests\.rs$$|/build\.rs$$)' \
		  --json --output-path build/coverage/rust.json
	python3 tests/coverage_gate.py build/coverage/rust.json

install: all
	install -Dm755 "$(CARGO_TARGET_DIR)/release/$(PACKAGE)" "$(DESTDIR)/usr/bin/$(PACKAGE)"
	install -Dm644 systemd/$(PACKAGE).service "$(DESTDIR)/usr/lib/systemd/system/$(PACKAGE).service"
	install -Dm644 systemd/$(PACKAGE).sysusers "$(DESTDIR)/usr/lib/sysusers.d/$(PACKAGE).conf"
	install -Dm644 systemd/$(PACKAGE).tmpfiles "$(DESTDIR)/usr/lib/tmpfiles.d/$(PACKAGE).conf"

install-check: all
	+set -eu; stage=$$(mktemp -d); trap 'rm -rf "$$stage"' EXIT; \
		$(MAKE) DESTDIR="$$stage" install; sh tests/installed.sh "$$stage"

dist:
	mkdir -p build
	tar --exclude=__pycache__ --transform 's,^,$(SOURCE)/,' -czf build/$(SOURCE).tar.gz \
		AGENTS.md QUALITY.md COPYING Cargo.toml Cargo.lock rust-toolchain.toml README.md \
		Makefile Doxyfile .github containers src tests systemd debian components/librptadvcontrollerapi/src/contract

debian-package-check: dist
	mkdir -p build/debian-source
	+set -eu; stage=$$(mktemp -d); trap 'rm -rf "$$stage"' EXIT; \
		tar -xzf build/$(SOURCE).tar.gz -C "$$stage"; \
		find "$$stage/$(SOURCE)/debian" -type f -exec chmod 0644 {} +; \
		chmod 0755 "$$stage/$(SOURCE)/debian/rules"; \
		(cd "$$stage/$(SOURCE)" && dpkg-buildpackage -us -uc -b); \
		cp "$$stage"/*.deb build/debian-source/
	sh tests/package-check.sh build/debian-source/$(PACKAGE)_*.deb

# dh_auto_test exercises the distribution source. package-check.sh runs the
# installed checks on the executable extracted from the resulting .deb.
platform-verify: override export DEB_BUILD_OPTIONS := $(filter-out nocheck,$(DEB_BUILD_OPTIONS))
platform-verify: debian-package-check

clean:
	cargo clean --target-dir "$(CURDIR)/target"
