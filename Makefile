# Native Debian 13 platform and artifact checks use the same resolved graph.
export RUSTFLAGS := -Dwarnings
export RUSTDOCFLAGS := -Dwarnings
export PYTHONDONTWRITEBYTECODE := 1
CHECK := --locked --workspace
.PHONY: quality lint static-analysis docs platform-verify coverage debian-package-check prepare

quality: lint static-analysis docs
lint:
	cargo fmt --all -- --check
	ruff check tests/*.py
	ruff format --check tests/*.py
	shellcheck tests/*.sh

static-analysis:
	cargo clippy $(CHECK) --all-targets -- -D warnings

docs:
	cargo doc $(CHECK) --no-deps --document-private-items

prepare:
	sh tests/prepare.sh

platform-verify: prepare
	cargo test $(CHECK) --all-targets
	sh tests/prepare.sh nginx
	python3 tests/management_nginx.py --controller-root build/ingress/controller --nginx build/ingress/nginx/usr/sbin/nginx
	sh tests/package.sh

coverage: export RUSTUP_TOOLCHAIN := nightly-2025-06-24
coverage:
	sh tests/prepare.sh schedule
	mkdir -p build/coverage
	python3 tests/test_coverage_export.py
	cargo llvm-cov $(CHECK) --branch --no-report
	python3 tests/export_rust_coverage.py cargo llvm-cov report \
		--ignore-filename-regex '(/tests[/.]|_tests\.rs$$|/build\.rs$$)' \
		--json --output-path build/coverage/management.json
	python3 tests/production_coverage.py build/coverage/management.json

debian-package-check: prepare
	sh tests/package.sh
