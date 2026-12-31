.DEFAULT_GOAL := all

CARGO ?= cargo
CARGO_FMT ?= cargo fmt
CARGO_CLIPPY ?= cargo clippy
CARGO_LLVM_COV ?= cargo llvm-cov
AUTOPKGTEST ?= autopkgtest
CC ?= cc
CLANG_FORMAT ?= clang-format
CLANG_TIDY ?= clang-tidy
CPPCHECK ?= cppcheck
DOXYGEN ?= doxygen
PKG_CONFIG ?= pkg-config
READELF ?= readelf
SHELLCHECK ?= shellcheck
PYTHON ?= python3

# Older Cppcheck releases do not implement --check-level. Use exhaustive
# analysis when available so the strict error exit does not mask a truncated
# branch analysis as a successful project check.
CPPHECK_EXHAUSTIVE := $(shell $(CPPCHECK) --help 2>&1 | grep -q -- '--check-level' && printf '%s' '--check-level=exhaustive')

PACKAGE := rate-adjusting-pcm-ring
CRATE := rate_adjusting_pcm_ring3
PACKAGE_VERSION ?= 3.0.0-alpha.9
SOVERSION := 3
PREFIX ?= /usr/local
DESTDIR ?=
LIBDIR ?= $(PREFIX)/lib
CARGO_TARGET_DIR ?= target
TARGET_RELEASE := $(CARGO_TARGET_DIR)/release
LIBRARY_BASENAME := lib$(CRATE)
TARGET_LIBRARY := $(TARGET_RELEASE)/$(LIBRARY_BASENAME).so
LIBRARY_VERSIONED := build/$(LIBRARY_BASENAME).so.$(SOVERSION).$(PACKAGE_VERSION)
LIBRARY_SONAME := build/$(LIBRARY_BASENAME).so.$(SOVERSION)
LIBRARY_LINK := build/$(LIBRARY_BASENAME).so
HEADER := include/rate_adjusting_pcm_ring3/rate_adjusting_pcm_ring3.h
RUST_SOURCES := $(wildcard src/*.rs)
RUST_PRODUCTION_SOURCES := $(filter-out src/tests.rs,$(RUST_SOURCES))
RUST_DOXYGEN_INPUT := build/doxygen-input
RUST_DOXYGEN_GENERATOR := tools/rust_to_doxygen.py
PC_TEMPLATE := rate_adjusting_pcm_ring3.pc.in
PC_FILE := build/rate_adjusting_pcm_ring3.pc
C_SMOKE_SOURCE := tests/descriptor_smoke.c
C_SMOKE_BINARY := build/descriptor-smoke
C_INTEGRATION_SOURCE := tests/plc_integration.c
C_ALLOCATION_GUARD := tests/allocation_guard.c
C_INTEGRATION_BINARY := build/plc-integration
DEBIAN_VERSION = $(shell dpkg-parsechangelog -S Version)
DEBIAN_ARCH = $(shell dpkg-architecture -qDEB_HOST_ARCH)
DEBIAN_MULTIARCH = $(shell dpkg-architecture -qDEB_HOST_MULTIARCH)
DEBIAN_SOURCE_PARENT = build/debian-source
DEBIAN_OUTPUT_DIR = $(abspath $(DEBIAN_SOURCE_PARENT))
DEBIAN_RUNTIME_DEB = $(DEBIAN_OUTPUT_DIR)/librate-adjusting-pcm-ring3_$(DEBIAN_VERSION)_$(DEBIAN_ARCH).deb
DEBIAN_DEV_DEB = $(DEBIAN_OUTPUT_DIR)/librate-adjusting-pcm-ring3-dev_$(DEBIAN_VERSION)_$(DEBIAN_ARCH).deb
DEBIAN_STAGE = build/debian-package-stage
AUTOPKGTEST_DIR = build/autopkgtest
# Use the project-owned Debian 13 quality base as an isolated package-test
# testbed.  The derived quality image remains the build environment.
AUTOPKGTEST_TESTBED_IMAGE ?= $(QUALITY_BASE_IMAGE)
AUTOPKGTEST_PROJECT_LABEL = org.rptadvanced.test.project=$(PACKAGE)
AUTOPKGTEST_SCOPE_LABEL = org.rptadvanced.test.scope=autopkgtest
COVERAGE_TOOLCHAIN ?= nightly-2025-02-20
COVERAGE_DIR = build/coverage
COVERAGE_TARGET_DIR = build/llvm-cov-target
COVERAGE_JSON = $(COVERAGE_DIR)/coverage.json
COVERAGE_PRODUCTION_ROOT = $(CURDIR)/src
QUALITY_BASE_IMAGE ?= ghcr.io/cpeter1207/rpt-advanced-quality-debian13:latest
QUALITY_IMAGE ?= $(PACKAGE)-quality:local
QUALITY_LAUNCHER = tools/run-in-quality-container.sh
SAMPLERATE_ADAPTER_DEB_DIR ?=

# The published adapter normally lives in the system multiarch library path.
# A local staged adapter can override this path for deterministic testing.
SAMPLERATE_ADAPTER_LIBDIR ?= $(shell $(PKG_CONFIG) --variable=libdir rptadv_samplerate_adapter 2>/dev/null || printf '%s' /usr/lib)
export SAMPLERATE_ADAPTER_LIBDIR

SONAME_RUSTFLAGS = $(RUSTFLAGS) -L native=$(SAMPLERATE_ADAPTER_LIBDIR) -C link-arg=-Wl,-soname,$(LIBRARY_BASENAME).so.$(SOVERSION)
C_WARNINGS = -std=c11 -Wall -Wextra -Wpedantic -Werror


.PHONY: all quality lint static-analysis docs test coverage install adapter-debs install-check \
	debian-package-check autopkgtest dist distcheck platform-verify ci quality-image container-ci container-coverage clean FORCE

all: $(LIBRARY_VERSIONED) $(LIBRARY_SONAME) $(LIBRARY_LINK)

build:
	mkdir -p $@

$(TARGET_LIBRARY): Cargo.toml Cargo.lock $(RUST_SOURCES)
	RUSTFLAGS="$(SONAME_RUSTFLAGS)" $(CARGO) build --release --locked

$(LIBRARY_VERSIONED): $(TARGET_LIBRARY) | build
	cp $(TARGET_LIBRARY) $@

$(LIBRARY_SONAME): $(LIBRARY_VERSIONED)
	ln -sf $(notdir $<) $@

$(LIBRARY_LINK): $(LIBRARY_SONAME)
	ln -sf $(notdir $<) $@

$(PC_FILE): $(PC_TEMPLATE) FORCE | build
	sed -e 's|@PREFIX@|$(PREFIX)|' -e 's|@LIBDIR@|$(LIBDIR)|' \
		-e 's|@VERSION@|$(PACKAGE_VERSION)|' $< > $@

quality: lint static-analysis docs

lint:
	$(CARGO_FMT) --check
	$(CLANG_FORMAT) --dry-run --Werror $(HEADER) $(C_SMOKE_SOURCE) $(C_INTEGRATION_SOURCE) $(C_ALLOCATION_GUARD)
	$(SHELLCHECK) tools/run-in-quality-container.sh debian/tests/install-check

static-analysis:
	RUSTFLAGS="-L native=$(SAMPLERATE_ADAPTER_LIBDIR)" $(CARGO_CLIPPY) --all-targets --all-features -- -D warnings
	$(PYTHON) -m py_compile $(RUST_DOXYGEN_GENERATOR)
	$(CPPCHECK) $(CPPHECK_EXHAUSTIVE) --force --enable=warning,style,performance,portability \
		--error-exitcode=1 --std=c11 -Iinclude $(C_SMOKE_SOURCE) $(C_INTEGRATION_SOURCE) $(C_ALLOCATION_GUARD)
	$(CLANG_TIDY) $(C_SMOKE_SOURCE) $(C_INTEGRATION_SOURCE) $(C_ALLOCATION_GUARD) --warnings-as-errors='*' -- $(C_WARNINGS) -Iinclude

docs: | build
	rm -rf $(RUST_DOXYGEN_INPUT)
	$(PYTHON) $(RUST_DOXYGEN_GENERATOR) $(RUST_DOXYGEN_INPUT) $(RUST_PRODUCTION_SOURCES)
	$(DOXYGEN) Doxyfile
	test ! -s build/doxygen-warnings.log
	RUSTDOCFLAGS="-D warnings" $(CARGO) doc --no-deps --document-private-items --locked

test: all
	LD_LIBRARY_PATH="$(CURDIR)/build:$(SAMPLERATE_ADAPTER_LIBDIR):$$LD_LIBRARY_PATH" \
		RUSTFLAGS="-L native=$(SAMPLERATE_ADAPTER_LIBDIR)" $(CARGO) test --all-targets --locked
	$(MAKE) $(C_SMOKE_BINARY)
	LD_LIBRARY_PATH="$(CURDIR)/build:$(SAMPLERATE_ADAPTER_LIBDIR):$$LD_LIBRARY_PATH" ./$(C_SMOKE_BINARY)
	$(MAKE) $(C_INTEGRATION_BINARY)
	LD_LIBRARY_PATH="$(CURDIR)/build:$(SAMPLERATE_ADAPTER_LIBDIR):$$LD_LIBRARY_PATH" ./$(C_INTEGRATION_BINARY)

build/%.o: tests/%.c $(HEADER) | build
	$(CC) $(C_WARNINGS) -Iinclude -c $< -o $@

$(C_INTEGRATION_BINARY): build/plc_integration.o build/allocation_guard.o $(LIBRARY_LINK) | build
	$(CC) build/plc_integration.o build/allocation_guard.o -Lbuild -L$(SAMPLERATE_ADAPTER_LIBDIR) \
		-l$(CRATE) -Wl,-rpath,'$$ORIGIN' \
		-Wl,-rpath-link,$(SAMPLERATE_ADAPTER_LIBDIR) -o $@

$(C_SMOKE_BINARY): build/descriptor_smoke.o $(LIBRARY_LINK) | build
	$(CC) $< -Lbuild -L$(SAMPLERATE_ADAPTER_LIBDIR) \
		-l$(CRATE) -Wl,-rpath,'$$ORIGIN' \
		-Wl,-rpath-link,$(SAMPLERATE_ADAPTER_LIBDIR) -o $@

coverage:
	rm -rf $(COVERAGE_DIR) $(COVERAGE_TARGET_DIR)
	mkdir -p $(COVERAGE_DIR)
	LD_LIBRARY_PATH="$(SAMPLERATE_ADAPTER_LIBDIR):$$LD_LIBRARY_PATH" \
		RUSTFLAGS="-L native=$(SAMPLERATE_ADAPTER_LIBDIR)" \
		RUSTUP_TOOLCHAIN=$(COVERAGE_TOOLCHAIN) CARGO_LLVM_COV_TARGET_DIR=$(abspath $(COVERAGE_TARGET_DIR)) \
		$(CARGO_LLVM_COV) --all-targets --locked --branch --json --output-path $(COVERAGE_JSON)
	$(PYTHON) -c 'import json, os, sys; report=json.load(open(sys.argv[1], encoding="utf-8")); root=os.path.realpath(sys.argv[2]); files={}; [files.setdefault(path, entry["summary"]) for datum in report.get("data", []) for entry in datum.get("files", []) for path in (os.path.realpath(entry["filename"]),) if os.path.commonpath((root, path)) == root and os.path.basename(path) != "tests.rs" and "{}tests{}".format(os.path.sep, os.path.sep) not in path]; failures=[(path, metric, summary.get(metric, {})) for path, summary in sorted(files.items()) for metric in ("lines", "branches") if not isinstance(summary.get(metric), dict) or summary[metric].get("covered") != summary[metric].get("count")]; print("verified production coverage for {} source files".format(len(files))); [print("{}: {} {}/{}".format(path, metric, values.get("covered", "missing"), values.get("count", "missing")), file=sys.stderr) for path, metric, values in failures]; raise SystemExit(1 if not files or failures else 0)' $(COVERAGE_JSON) $(COVERAGE_PRODUCTION_ROOT)

install: all $(PC_FILE)
	install -d $(DESTDIR)$(LIBDIR) \
		$(DESTDIR)$(PREFIX)/include/rate_adjusting_pcm_ring3 \
		$(DESTDIR)$(LIBDIR)/pkgconfig
	install -m 0755 $(LIBRARY_VERSIONED) $(DESTDIR)$(LIBDIR)/
	ln -sf $(notdir $(LIBRARY_VERSIONED)) $(DESTDIR)$(LIBDIR)/$(notdir $(LIBRARY_SONAME))
	ln -sf $(notdir $(LIBRARY_SONAME)) $(DESTDIR)$(LIBDIR)/$(notdir $(LIBRARY_LINK))
	install -m 0644 $(HEADER) $(DESTDIR)$(PREFIX)/include/rate_adjusting_pcm_ring3/
	install -m 0644 $(PC_FILE) $(DESTDIR)$(LIBDIR)/pkgconfig/

install-check: all
	rm -rf build/stage
	$(MAKE) PREFIX=$(CURDIR)/build/stage/usr LIBDIR=$(CURDIR)/build/stage/usr/lib install
	test -z "$$(find build/stage/usr/lib -maxdepth 1 -name 'librate_adjusting_pcm_ring.so*' -print -quit)"
	test -z "$$(find build/stage/usr/lib -maxdepth 1 -name 'librate_adjusting_pcm_ring2*' -print -quit)"
	test ! -e build/stage/usr/include/rate_adjusting_pcm_ring/rate_adjusting_pcm_ring.h
	test ! -e build/stage/usr/lib/pkgconfig/rate_adjusting_pcm_ring.pc
	test ! -e build/stage/usr/include/rate_adjusting_pcm_ring2
	test ! -e build/stage/usr/lib/pkgconfig/rate_adjusting_pcm_ring2.pc
	test -f build/stage/usr/lib/$(notdir $(LIBRARY_VERSIONED))
	test -L build/stage/usr/lib/$(notdir $(LIBRARY_SONAME))
	test -L build/stage/usr/lib/$(notdir $(LIBRARY_LINK))
	test ! -e build/stage/usr/lib/$(LIBRARY_BASENAME).a
	$(READELF) -d build/stage/usr/lib/$(notdir $(LIBRARY_VERSIONED)) | \
		grep -F '$(LIBRARY_BASENAME).so.$(SOVERSION)'
	$(READELF) -d build/stage/usr/lib/$(notdir $(LIBRARY_VERSIONED)) | \
		grep -F 'librptadv_samplerate_adapter.so.2'
	! $(READELF) -d build/stage/usr/lib/$(notdir $(LIBRARY_VERSIONED)) | grep -F 'libsamplerate.so'
	$(READELF) --dyn-syms --wide build/stage/usr/lib/$(notdir $(LIBRARY_VERSIONED)) | \
		grep -E '[[:space:]]rpcr3_descriptor$$'
	! $(READELF) --dyn-syms --wide build/stage/usr/lib/$(notdir $(LIBRARY_VERSIONED)) | \
		grep -E '[[:space:]]rpcr2_descriptor$$'
	test -f build/stage/usr/include/rate_adjusting_pcm_ring3/$(notdir $(HEADER))
	test -f build/stage/usr/lib/pkgconfig/rate_adjusting_pcm_ring3.pc
	PKG_CONFIG_PATH=$(CURDIR)/build/stage/usr/lib/pkgconfig \
		$(CC) $(C_WARNINGS) $(C_SMOKE_SOURCE) \
		$$(PKG_CONFIG_PATH=$(CURDIR)/build/stage/usr/lib/pkgconfig $(PKG_CONFIG) --cflags --libs rate_adjusting_pcm_ring3) \
		-Wl,-rpath,$(CURDIR)/build/stage/usr/lib -Wl,-rpath,$(SAMPLERATE_ADAPTER_LIBDIR) \
		-Wl,-rpath-link,$(SAMPLERATE_ADAPTER_LIBDIR) \
		-o build/stage/descriptor-smoke
	LD_LIBRARY_PATH="$(CURDIR)/build/stage/usr/lib:$(SAMPLERATE_ADAPTER_LIBDIR):$$LD_LIBRARY_PATH" \
		build/stage/descriptor-smoke

adapter-debs:
	test -n "$(SAMPLERATE_ADAPTER_DEB_DIR)"
	test -d "$(SAMPLERATE_ADAPTER_DEB_DIR)"
	test "$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter2_*.deb' | wc -l)" -eq 1
	test "$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter-dev_*.deb' | wc -l)" -eq 1

debian-package-check: dist adapter-debs
	rm -rf $(DEBIAN_SOURCE_PARENT) $(DEBIAN_STAGE)
	mkdir -p $(DEBIAN_SOURCE_PARENT)
	build_root=$$(mktemp -d); \
	trap 'rm -rf "$$build_root"' EXIT; \
	tar -C "$$build_root" -xzf build/$(PACKAGE)-$(PACKAGE_VERSION).tar.gz; \
	source_dir="$$build_root/$(PACKAGE)-$(PACKAGE_VERSION)"; \
	chmod 0644 "$$source_dir"/debian/changelog "$$source_dir"/debian/control \
		"$$source_dir"/debian/copyright "$$source_dir"/debian/*.docs \
		"$$source_dir"/debian/*.install "$$source_dir"/debian/source/*; \
	chmod 0755 "$$source_dir"/debian/rules; \
	cd "$$source_dir" && dpkg-buildpackage -us -uc -b && \
	cp "target/release/$(LIBRARY_BASENAME).so" "$(DEBIAN_OUTPUT_DIR)/" && \
	cp "$$build_root"/*.deb "$(DEBIAN_OUTPUT_DIR)/"
	test -z "$$(find "$(DEBIAN_OUTPUT_DIR)" -maxdepth 1 -type f \
		\( -name 'librate-adjusting-pcm-ring1_*.deb' -o \
		-name 'librate-adjusting-pcm-ring-dev_*.deb' -o \
		-name 'librate-adjusting-pcm-ring2_*.deb' -o \
		-name 'librate-adjusting-pcm-ring2-dev_*.deb' \) -print -quit)"
	test -f "$(DEBIAN_RUNTIME_DEB)"
	test -f "$(DEBIAN_DEV_DEB)"
	rm -rf $(DEBIAN_STAGE)
	mkdir -p $(DEBIAN_STAGE)
	dpkg-deb --extract "$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter2_*.deb')" $(DEBIAN_STAGE)
	dpkg-deb --extract "$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter-dev_*.deb')" $(DEBIAN_STAGE)
	dpkg-deb --extract "$(DEBIAN_RUNTIME_DEB)" $(DEBIAN_STAGE)
	dpkg-deb --extract "$(DEBIAN_DEV_DEB)" $(DEBIAN_STAGE)
	test -z "$$(find "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)" -maxdepth 1 \
		-name 'librate_adjusting_pcm_ring.so*' -print -quit)"
	test -z "$$(find "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)" -maxdepth 1 \
		-name 'librate_adjusting_pcm_ring2*' -print -quit)"
	test ! -e "$(DEBIAN_STAGE)/usr/include/rate_adjusting_pcm_ring/rate_adjusting_pcm_ring.h"
	test ! -e "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/pkgconfig/rate_adjusting_pcm_ring.pc"
	test ! -e "$(DEBIAN_STAGE)/usr/include/rate_adjusting_pcm_ring2"
	test ! -e "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/pkgconfig/rate_adjusting_pcm_ring2.pc"
	test ! -e "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).a"
	test -L "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).so"
	test -f "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/librptadv_samplerate_adapter.so.2"
	$(READELF) -d "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).so.$(SOVERSION)" | \
		grep -F 'librptadv_samplerate_adapter.so.2'
	! $(READELF) -d "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).so.$(SOVERSION)" | grep -F 'libsamplerate.so'
	$(READELF) --dyn-syms --wide "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).so.$(SOVERSION)" | \
		grep -E '[[:space:]]rpcr3_descriptor$$'
	! $(READELF) --dyn-syms --wide "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).so.$(SOVERSION)" | \
		grep -E '[[:space:]]rpcr2_descriptor$$'
	test -f "$(DEBIAN_STAGE)/usr/include/rate_adjusting_pcm_ring3/$(notdir $(HEADER))"
	test -f "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/pkgconfig/rate_adjusting_pcm_ring3.pc"
	PKG_CONFIG_PATH=$(CURDIR)/$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/pkgconfig \
		PKG_CONFIG_SYSROOT_DIR=$(CURDIR)/$(DEBIAN_STAGE) $(CC) $(C_WARNINGS) $(C_SMOKE_SOURCE) \
		$$(PKG_CONFIG_PATH=$(CURDIR)/$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/pkgconfig PKG_CONFIG_SYSROOT_DIR=$(CURDIR)/$(DEBIAN_STAGE) $(PKG_CONFIG) --cflags --libs rate_adjusting_pcm_ring3) \
		-Wl,-rpath,$(CURDIR)/$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH) \
		-Wl,-rpath-link,$(CURDIR)/$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH) \
		-o $(DEBIAN_STAGE)/descriptor-smoke
	LD_LIBRARY_PATH="$(CURDIR)/$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)" \
		$(DEBIAN_STAGE)/descriptor-smoke

.PHONY: installed-package-test qualified-platform
autopkgtest: debian-package-check adapter-debs
	$(MAKE) installed-package-test

installed-package-test: adapter-debs
	rm -rf $(AUTOPKGTEST_DIR)
	mkdir -p $(AUTOPKGTEST_DIR)
	set -eu; \
	cleanup() { \
		docker container ls --all --quiet --filter 'label=rpt_advanced.test=true' \
			--filter 'label=$(AUTOPKGTEST_PROJECT_LABEL)' \
			--filter 'label=$(AUTOPKGTEST_SCOPE_LABEL)' | \
			xargs -r docker container rm --force >/dev/null 2>&1 || true; \
	}; \
	cleanup; \
	trap 'status=$$?; cleanup; exit $$status' EXIT; \
	$(AUTOPKGTEST) -U --output-dir $(AUTOPKGTEST_DIR) \
		$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter2_*.deb') \
		$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter-dev_*.deb') \
		$(DEBIAN_RUNTIME_DEB) $(DEBIAN_DEV_DEB) . -- \
		docker --no-init $(AUTOPKGTEST_TESTBED_IMAGE) \
		--label rpt_advanced.test=true \
		--label $(AUTOPKGTEST_PROJECT_LABEL) \
		--label $(AUTOPKGTEST_SCOPE_LABEL)

dist: | build
	rm -rf build/dist
	mkdir -p build/dist/$(PACKAGE)-$(PACKAGE_VERSION)
	tar --exclude=.git --exclude=.work --exclude=build --exclude=target \
		--exclude='*/__pycache__' --exclude='*.pyc' \
		--exclude=debian/.debhelper --exclude=debian/debhelper-build-stamp \
		--exclude=debian/files --exclude=debian/tmp \
		--exclude=debian/librate-adjusting-pcm-ring3 \
		--exclude=debian/librate-adjusting-pcm-ring3-dev \
		--exclude='debian/*.substvars' --exclude='debian/*.debhelper.log' \
		--transform='s|^|$(PACKAGE)-$(PACKAGE_VERSION)/|' -czf build/$(PACKAGE)-$(PACKAGE_VERSION).tar.gz \
		AGENTS.md COPYING Cargo.lock Cargo.toml Doxyfile Makefile QUALITY.md README.md \
		rate_adjusting_pcm_ring3.pc.in rust-toolchain.toml containers debian include src tests tools

distcheck: dist
	! tar -tzf build/$(PACKAGE)-$(PACKAGE_VERSION).tar.gz | \
		grep -E '/debian/(\.debhelper/|debhelper-build-stamp$$|files$$|tmp/|librate-adjusting-pcm-ring(1|-dev|2|2-dev|3|3-dev)/|.*\.(substvars|debhelper\.log)$$)'
	! tar -tzf build/$(PACKAGE)-$(PACKAGE_VERSION).tar.gz | \
		grep -E '/(include/rate_adjusting_pcm_ring2/|rate_adjusting_pcm_ring2\.pc\.in$$|debian/librate-adjusting-pcm-ring2(-dev)?\.(install|docs)$$)'
	! tar -tzf build/$(PACKAGE)-$(PACKAGE_VERSION).tar.gz | \
		grep -E '/(rate_adjusting_pcm_ring\.pc\.in|src/(legacy_bridge(/tests)?\.rs|rate_adjusting_pcm_ring\.c)|include/rate_adjusting_pcm_ring\.h|tests/test_(ring|consumer)\.c|debian/librate-adjusting-pcm-ring(1|-dev)\.(install|docs))$$'
	rm -rf build/dist-unpacked
	mkdir -p build/dist-unpacked
	tar -C build/dist-unpacked -xzf build/$(PACKAGE)-$(PACKAGE_VERSION).tar.gz
	$(MAKE) -C build/dist-unpacked/$(PACKAGE)-$(PACKAGE_VERSION) \
		SAMPLERATE_ADAPTER_LIBDIR=$(SAMPLERATE_ADAPTER_LIBDIR) install-check

# The Debian build compiles the source distribution first. Exercise its unstripped
# library in the workspace and in the installation test of the unpacked source.
qualified-platform: debian-package-check
	raw_id=$$($(READELF) -n "$(DEBIAN_OUTPUT_DIR)/$(LIBRARY_BASENAME).so" | awk '/Build ID:/ {print $$3}'); \
	pkg_id=$$($(READELF) -n "$(DEBIAN_STAGE)/usr/lib/$(DEBIAN_MULTIARCH)/$(LIBRARY_BASENAME).so.$(SOVERSION)" | awk '/Build ID:/ {print $$3}'); \
	test -n "$$raw_id" && test "$$raw_id" = "$$pkg_id" && echo "Qualified PCM build ID $$raw_id"
	mkdir -p "$(TARGET_RELEASE)"
	cp "$(DEBIAN_OUTPUT_DIR)/$(LIBRARY_BASENAME).so" "$(TARGET_LIBRARY)"
	$(MAKE) CARGO_TARGET_DIR="$(abspath $(CARGO_TARGET_DIR))" test install-check installed-package-test distcheck $(EXTRA_QUALITY_TARGETS)

platform-verify: test coverage install-check autopkgtest distcheck

ci: quality platform-verify

quality-image:
	test -n "$(SAMPLERATE_ADAPTER_DEB_DIR)"
	test -d "$(SAMPLERATE_ADAPTER_DEB_DIR)"
	test "$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter2_*.deb' | wc -l)" -eq 1
	test "$$(find "$(SAMPLERATE_ADAPTER_DEB_DIR)" -maxdepth 1 -type f -name 'librptadv-samplerate-adapter-dev_*.deb' | wc -l)" -eq 1
	docker image pull $(QUALITY_BASE_IMAGE)
	test "$(AUTOPKGTEST_TESTBED_IMAGE)" = "$(QUALITY_BASE_IMAGE)" || \
		docker image pull $(AUTOPKGTEST_TESTBED_IMAGE)
	base_image=$$(docker image inspect --format '{{index .RepoDigests 0}}' $(QUALITY_BASE_IMAGE)); \
	test -n "$$base_image" && test "$$base_image" != '<no value>'; \
	docker build --pull --build-context samplerate_adapter_debs=$(abspath $(SAMPLERATE_ADAPTER_DEB_DIR)) \
		--build-arg BASE_IMAGE="$$base_image" --tag $(QUALITY_IMAGE) \
		--file containers/quality.Dockerfile containers

container-coverage: quality-image
	RPTADV_CONTAINER_PULL=0 sh $(QUALITY_LAUNCHER) $(QUALITY_IMAGE) $(MAKE) coverage

# Only the complete package gate needs nested Docker for autopkgtest.  Keep
# coverage and targeted quality commands socket-free by default.
container-ci: quality-image
	RPTADV_CONTAINER_PULL=0 RPTADV_CONTAINER_DOCKER_SOCKET=1 \
		sh $(QUALITY_LAUNCHER) $(QUALITY_IMAGE) $(MAKE) ci

clean:
	rm -rf build target

FORCE:
