.DEFAULT_GOAL := all
CC ?= cc
CARGO ?= cargo
CARGO_TARGET_DIR ?= target
export CARGO_TARGET_DIR
export RPTADV_GATEWAY_PCM_INCLUDE ?= /usr/include
prefix ?= /usr
multiarch := $(shell $(CC) -print-multiarch)
export RPTADV_SIP_TEST_PROVIDER ?= /usr/lib/$(multiarch)/librptadv_sip_adapter.so.2
libdir := $(prefix)/lib/$(multiarch)/rpt_advanced
docdir := $(prefix)/share/doc/rpt-advanced
DESTDIR ?=
VERSION ?= 0.1.0-alpha25
DIST_NAME := rpt_advanced-$(VERSION)
CFLAGS ?= -O2 -g
HEADERS := rust/product/include/rptadv_product.h rust/control-abi/include/rptadv_control_adapter.h rust/control-standalone-adapter/include/rptadv_control_standalone_adapter.h rust/file-adapter/include/rptadv_file_adapter.h rust/speech-adapter/include/rptadv_speech_adapter.h rust/media-support/include/rptadv_media_types.h
CPPFLAGS += $(addprefix -I,$(dir $(HEADERS)))
CPPFLAGS += -I/usr/include/rptadv-system-jitter -I/usr/include/rptadv-system-resolver
CPPFLAGS += -I/usr/include/rptadv-system-gpiod -I/usr/include/rptadv-system-hwmon
CPPFLAGS += -I$(or $(RPTADV_CODEC_INCLUDE),/usr/include/rptadv-codec)
MEDIA_ADAPTERS := file speech
STANDALONE_ADAPTERS := control_standalone
NETWORK_ADAPTERS := jitter resolver
NETWORK_LIBRARIES := $(addprefix build/librptadv_,$(addsuffix _adapter.so.1,$(NETWORK_ADAPTERS)))
SITE_ADAPTERS := gpiod hwmon
MEDIA_LIBRARIES := $(addprefix build/librptadv_,$(addsuffix _adapter.so.2,$(MEDIA_ADAPTERS)))
LIBRARIES := $(MEDIA_LIBRARIES) build/librptadv_product.so.3
STANDALONE_LIBRARIES := $(addprefix build/librptadv_,$(addsuffix _adapter.so.1,$(STANDALONE_ADAPTERS)))
SITE_LIBRARIES := $(addprefix build/librptadv_,$(addsuffix _adapter.so.1,$(SITE_ADAPTERS)))
RUST_OUTPUT := $(abspath $(CARGO_TARGET_DIR))/release
SHIPPED_RUST_PACKAGES := rpt-advanced-standalone rpt-advanced-cli rptadv-product \
	$(addprefix rptadv-,$(addsuffix -adapter,$(subst _,-,$(MEDIA_ADAPTERS) $(STANDALONE_ADAPTERS))))
RUST_BUILD_SELECTION = $(addprefix -p ,$(SHIPPED_RUST_PACKAGES))
TEST_ENV = LIBRARY_PATH="$(RUST_OUTPUT):$$LIBRARY_PATH" LD_LIBRARY_PATH="$(CURDIR)/build:$$LD_LIBRARY_PATH" RPT_ADVANCED_LIBDIR="$(CURDIR)/build"
NATIVE_REVIEW_TEST := tests/managed_station_fixture/run_reviews.py
NATIVE_REVIEW_SPEECH := tests/managed_station_fixture/terminal_speech_worker.py tests/managed_station_fixture/terminal_station.py
NATIVE_REVIEW_SERIAL := tests/managed_station_fixture/sa818_peer.py
FILE_FD_FIXTURE := rust/media-support/tests/fixtures/read_only_fd.c
MANAGED_PHONE_SUITE := tests/run_phone_managed_suite.py
MANUALS := README.md QUALITY.md AGENTS.md WISHLIST.md COPYING $(wildcard doc/*.md doc/architecture/*.md doc/architecture/decisions/*.md)
DIST_FILES := Makefile COPYING AGENTS.md Doxyfile .clang-format .gitignore .github/dependencies.json Cargo.toml Cargo.lock rust-toolchain.toml rust $(wildcard tests/*.py) tests/test_product_abi.c tests/test_jitter_ring.c tests/test_radio_interlock.c examples doc debian README.md QUALITY.md WISHLIST.md
DIST_FILES += services/api/components/librptadvcontrollerapi/src/contract
DIST_FILES += tests/test_site_gpio_abi.c tests/test_site_hwmon_abi.c
DIST_FILES += tests/managed_station_fixture/audio.c tests/managed_station_fixture/gpio.c \
	$(NATIVE_REVIEW_SERIAL) $(NATIVE_REVIEW_TEST) $(NATIVE_REVIEW_SPEECH)
DIST_FILES += repeater-management.schema.json tests/run_signed_phone_fixture_inside.sh
DIST_FILES += tests/run_signed_managed_fixture_inside.sh

.PHONY: all rust-build standalone-build standalone-check standalone-install artifacts quality lint static-analysis docs dependency-boundary product-surface product-abi-check rust-quality rust-check rust-coverage check coverage install install-check integration dist distcheck platform-verify ci clean
.PHONY: coverage-install-check coverage-integration integration-standalone
.PHONY: install-jitter-development jitter-ring-check radio-interlock-check
.PHONY: install-site-development
.PHONY: site-gpio-check site-hwmon-check sherpa-build sherpa-check install-sherpa
all: rust-build

build:
	mkdir -p $@

# Cargo owns incremental dependency tracking; Make never enumerates Rust source files.
.PHONY: check-provider-stage
check-provider-stage:
$(NETWORK_LIBRARIES) $(SITE_LIBRARIES): build/%: /usr/lib/$(multiarch)/% check-provider-stage | build
	@test ! -L "$@" || rm -f -- "$@"
	install -C -m 0755 "$<" "$@"

rust-build: sherpa-build $(NETWORK_LIBRARIES) $(SITE_LIBRARIES) | build
# The native gate can stage the exact release outputs from its Debian build.
ifneq ($(RPTADV_REUSE_NATIVE_RELEASE),1)
	$(CARGO) build --locked --release $(RUST_BUILD_SELECTION)
endif
	@set -e; for name in $(STANDALONE_ADAPTERS); do \
		install -p -m 0755 "$(RUST_OUTPUT)/librptadv_$${name}_adapter.so" "build/librptadv_$${name}_adapter.so.1"; \
	done
	@set -e; for name in $(MEDIA_ADAPTERS); do \
		install -p -m 0755 "$(RUST_OUTPUT)/librptadv_$${name}_adapter.so" "build/librptadv_$${name}_adapter.so.2"; \
	done
	install -p -m 0755 "$(RUST_OUTPUT)/librptadv_product.so" "build/librptadv_product.so.3"
	install -p -m 0755 "$(RUST_OUTPUT)/rpt-advanced" "build/rpt-advanced"

sherpa-build: | build
	sh debian/prepare-sherpa-assets.sh "$(CURDIR)/build"
ifneq ($(RPTADV_REUSE_NATIVE_RELEASE),1)
	SHERPA_ONNX_LIB_DIR="$(CURDIR)/build/sherpa-runtime" \
		PIPER_PHONEMIZE_LIB_DIR="$(CURDIR)/build/sherpa-runtime" \
		$(CARGO) build --locked --release --manifest-path rust/sherpa-speech/Cargo.toml \
			--target-dir "$(CARGO_TARGET_DIR)"
endif
	install -m 0755 "$(RUST_OUTPUT)/sherpa-speech" build/sherpa-speech

sherpa-check: sherpa-build
	LD_LIBRARY_PATH="$(CURDIR)/build/sherpa-runtime:$$LD_LIBRARY_PATH" \
		SHERPA_ONNX_LIB_DIR="$(CURDIR)/build/sherpa-runtime" \
		PIPER_PHONEMIZE_LIB_DIR="$(CURDIR)/build/sherpa-runtime" \
		$(CARGO) test --locked --release --manifest-path rust/sherpa-speech/Cargo.toml \
			--target-dir "$(CARGO_TARGET_DIR)"

install-sherpa: sherpa-build
	install -D -m 0755 build/sherpa-speech "$(DESTDIR)$(libdir)/sherpa/sherpa-speech"
	install -d "$(DESTDIR)$(libdir)/sherpa/sherpa-runtime" "$(DESTDIR)$(prefix)/share/rpt-advanced/voices/amy-low"
	install -m 0755 build/sherpa-runtime/*.so "$(DESTDIR)$(libdir)/sherpa/sherpa-runtime/"
	cp -a build/espeak-ng-data "$(DESTDIR)$(libdir)/sherpa/"
	install -m 0644 build/amy-low/* "$(DESTDIR)$(prefix)/share/rpt-advanced/voices/amy-low/"

standalone-build: rust-build

standalone-check: standalone-build sherpa-check
	$(TEST_ENV) python3 $(MANAGED_PHONE_SUITE) native "$(CARGO)" --locked -p rpt-advanced-standalone
	$(MAKE) -o rust-build jitter-ring-check
	python3 tests/test_standalone_service.py
	python3 tests/test_package_combinations.py

$(LIBRARIES) $(STANDALONE_LIBRARIES): rust-build
	@test -f $@

artifacts: all product-abi-check
	python3 tests/test_rust_product_surface.py --artifacts build
	python3 tests/test_rust_product_surface.py --package debian/control

product-surface:
	python3 tests/test_rust_product_surface.py

dependency-boundary:
	python3 tests/test_asterisk_independence.py

lint:
	$(CARGO) fmt --all -- --check
	$(CARGO) fmt --manifest-path rust/sherpa-speech/Cargo.toml -- --check
	clang-format --dry-run --Werror $(HEADERS) tests/test_product_abi.c tests/test_jitter_ring.c tests/test_radio_interlock.c
	clang-format --dry-run --Werror tests/test_site_gpio_abi.c tests/test_site_hwmon_abi.c $(FILE_FD_FIXTURE)
	ruff check tests/*.py $(NATIVE_REVIEW_TEST) $(NATIVE_REVIEW_SPEECH) $(NATIVE_REVIEW_SERIAL)
	ruff format --check tests/*.py $(NATIVE_REVIEW_TEST) $(NATIVE_REVIEW_SPEECH) $(NATIVE_REVIEW_SERIAL)

static-analysis: dependency-boundary product-surface
	cppcheck --check-level=exhaustive --enable=warning,style,performance,portability --error-exitcode=1 --std=c11 tests/test_radio_interlock.c tests/test_site_gpio_abi.c tests/test_site_hwmon_abi.c $(FILE_FD_FIXTURE)
	$(TEST_ENV) $(CARGO) clippy --locked --workspace --all-targets -- -D warnings

rust-quality:
	$(CARGO) fmt --all -- --check
	$(TEST_ENV) $(CARGO) clippy --locked --workspace --all-targets -- -D warnings
	RUSTDOCFLAGS="-D warnings" $(CARGO) doc --locked --workspace --no-deps

docs: | build
	doxygen Doxyfile
	RUSTDOCFLAGS="-D warnings" $(CARGO) doc --locked --workspace --no-deps
	python3 tests/test_rust_product_surface.py --rustdoc $(CARGO_TARGET_DIR)/doc

quality: lint static-analysis docs

check: rust-build sherpa-check jitter-ring-check radio-interlock-check site-gpio-check site-hwmon-check file-fd-check
	$(TEST_ENV) python3 $(MANAGED_PHONE_SUITE) native "$(CARGO)" --locked --workspace

rust-check: rust-quality check

# Missing branch instrumentation is a failure, never an implicit coverage pass.
# Reuse the exact workspace test configuration for the coverage reviewers.
COVERAGE_TOOLCHAIN ?= nightly-2025-06-24
rust-coverage: | build
	mkdir -p build/coverage
	python3 tests/test_coverage_export.py
	+@set -e; export RUSTUP_TOOLCHAIN=$(COVERAGE_TOOLCHAIN); \
		export CARGO_TARGET_DIR="$(abspath $(CARGO_TARGET_DIR))/llvm-cov-target"; \
		eval "$$($(CARGO) llvm-cov show-env --branch --export-prefix)"; \
		$(CARGO) llvm-cov clean --workspace; \
		export RPT_ADVANCED_LIBDIR="$(CURDIR)/build"; \
		$(MAKE) CARGO_TARGET_DIR="$$CARGO_TARGET_DIR" RUST_BUILD_SELECTION=--workspace all; \
		export LIBRARY_PATH="$$CARGO_TARGET_DIR/release:$$LIBRARY_PATH"; \
		export LD_LIBRARY_PATH="$(CURDIR)/build:$$LD_LIBRARY_PATH"; \
		integration_status=0; \
		python3 $(MANAGED_PHONE_SUITE) coverage "$(CARGO)" --locked --release --workspace --all-targets --no-fail-fast || integration_status=$$?; \
		reviewers=$$(PYTHONPATH=tests/managed_station_fixture python3 -B -c \
			'import sys; from run_reviews import coverage_reviewers; print(*coverage_reviewers(sys.argv[1]), sep="\n")' \
			"$(CARGO)") || integration_status=$$?; \
		reviewer=$$(printf '%s\n' "$$reviewers" | sed -n '1p'); \
		export RPTADV_COVERAGE_PEER_REVIEWER=$$(printf '%s\n' "$$reviewers" | sed -n '2p'); \
		export RPTADV_COVERAGE_STANDALONE_REVIEWER=$$(printf '%s\n' "$$reviewers" | sed -n '3p'); \
		if [ -n "$$reviewer" ]; then \
			printf 'Pinned workspace coverage reviewers: '; sha256sum "$$reviewer" "$$RPTADV_COVERAGE_PEER_REVIEWER" "$$RPTADV_COVERAGE_STANDALONE_REVIEWER"; \
		fi; \
		if [ -n "$${RPTADV_TURN_COVERAGE_RUNNER:-}" ]; then \
			python3 rust/peer-support/tests/fixtures/run-webrtc-turn.py \
				--coverage "$(CARGO)" "$$RPTADV_TURN_COVERAGE_RUNNER" || integration_status=$$?; \
		fi; \
		$(CARGO) test --locked --release --workspace --all-targets \
			webrtc::opus::tests::released_opus_negotiates_and_exports_frames_and_provenance \
			-- --ignored --exact || integration_status=$$?; \
		if [ -n "$$reviewer" ]; then \
			export RPTADV_COVERAGE_REVIEWER="$$reviewer"; \
			$(MAKE) -o rust-build CARGO_TARGET_DIR="$$CARGO_TARGET_DIR" coverage-integration || integration_status=$$?; \
			if [ -n "$${RPTADV_ECHO_COVERAGE_RUNNER:-}" ]; then \
				sh "$$RPTADV_ECHO_COVERAGE_RUNNER" "$(CARGO)" || integration_status=$$?; \
			fi; \
			if [ -n "$${RPTADV_SA818_COVERAGE_RUNNER:-}" ]; then \
				sh "$$RPTADV_SA818_COVERAGE_RUNNER" "$$reviewer" || integration_status=$$?; \
			elif [ -n "$${RPTADV_COVERAGE_JOB_CONTAINER:-}" ]; then \
				echo 'Missing hosted SA818 coverage runner' >&2; integration_status=1; \
			fi; \
		fi; \
		if [ "$$integration_status" -ne 0 ]; then echo "Exporting partial coverage after integration failure" >&2; fi; \
		python3 tests/export_rust_coverage.py $(CARGO) llvm-cov report --release \
			--ignore-filename-regex '(/tests[/.]|_tests\.rs$$|/fixture\.rs$$|/build\.rs$$)' \
			--json --output-path build/coverage/rust.json; \
		exit "$$integration_status"
	python3 tests/test_rust_product_surface.py --coverage build/coverage/rust.json

build/test_product_abi: tests/test_product_abi.c rust/product/include/rptadv_product.h | build
	$(CC) $(CPPFLAGS) $(CFLAGS) -std=gnu11 -Wall -Wextra -Werror $< -ldl -o $@

product-abi-check: build/test_product_abi build/librptadv_product.so.3
	./build/test_product_abi "$(CURDIR)/build/librptadv_product.so.3"

.PHONY: file-fd-check
build/test_file_fd: $(FILE_FD_FIXTURE) rust/file-adapter/include/rptadv_file_adapter.h rust/media-support/include/rptadv_media_types.h | build
	$(CC) $(CPPFLAGS) $(CFLAGS) -std=c11 -Wall -Wextra -Werror -UNDEBUG $< -ldl -o $@

# The absolute test binary doubles as the decoder. A missing FD export is fatal.
file-fd-check: build/test_file_fd build/librptadv_file_adapter.so.2
	@set -e; work=$$(mktemp -d "$(CURDIR)/build/file-fd.XXXXXX"); \
		trap 'rm -rf -- "$$work"' EXIT HUP INT TERM; \
		cd "$$work"; "$(CURDIR)/$<" "$(CURDIR)/build/librptadv_file_adapter.so.2"

build/test_jitter_ring: tests/test_jitter_ring.c $(HEADERS) build/librptadv_jitter_adapter.so.1 | build
	$(CC) $(CPPFLAGS) $(CFLAGS) -std=c11 -Wall -Wextra -Werror -UNDEBUG $< \
		-Lbuild -l:librptadv_jitter_adapter.so.1 -lrate_adjusting_pcm_ring3 $(LDFLAGS) -o $@

jitter-ring-check: build/test_jitter_ring
	$(TEST_ENV) ./build/test_jitter_ring

build/test_radio_interlock: tests/test_radio_interlock.c | build
	$(CC) $(CPPFLAGS) $(CFLAGS) -std=c11 -Wall -Wextra -Werror -UNDEBUG $< \
		-lrptadvradio -lrptadv_gpio_adapter $(LDFLAGS) -o $@

radio-interlock-check: build/test_radio_interlock
	./build/test_radio_interlock

build/test_site_gpio_abi: tests/test_site_gpio_abi.c /usr/include/rptadv-system-gpiod/rptadv_gpiod_adapter.h | build
	$(CC) $(CPPFLAGS) $(CFLAGS) -std=c11 -Wall -Wextra -Werror -UNDEBUG $< -ldl -o $@

site-gpio-check: build/test_site_gpio_abi build/librptadv_gpiod_adapter.so.1
	./build/test_site_gpio_abi "$(CURDIR)/build/librptadv_gpiod_adapter.so.1"

build/test_site_hwmon_abi: tests/test_site_hwmon_abi.c /usr/include/rptadv-system-hwmon/rptadv_hwmon_adapter.h | build
	$(CC) $(CPPFLAGS) $(CFLAGS) -std=c11 -Wall -Wextra -Werror -UNDEBUG $< -ldl -o $@

site-hwmon-check: build/test_site_hwmon_abi build/librptadv_hwmon_adapter.so.1
	./build/test_site_hwmon_abi "$(CURDIR)/build/librptadv_hwmon_adapter.so.1"

coverage: rust-coverage

install-jitter-development:
	install -d $(DESTDIR)$(libdir) $(DESTDIR)$(prefix)/lib/$(multiarch)/pkgconfig
	ln -sfn librptadv_jitter_adapter.so.1 $(DESTDIR)$(libdir)/librptadv_jitter_adapter.so
	install -d $(DESTDIR)$(prefix)/include/rpt_advanced/jitter
	ln -sfn ../../rptadv-system-jitter/rptadv_jitter_adapter.h $(DESTDIR)$(prefix)/include/rpt_advanced/jitter/rptadv_jitter_adapter.h
	sed -e 's|@prefix@|$(prefix)|g' -e 's|@libdir@|$(libdir)|g' -e 's|@version@|$(VERSION)|g' \
		debian/rptadv_jitter_adapter.pc.in > $(DESTDIR)$(prefix)/lib/$(multiarch)/pkgconfig/rptadv_jitter_adapter.pc

install-site-development:
	install -d $(DESTDIR)$(libdir)
	@set -e; for name in $(SITE_ADAPTERS); do \
		ln -sfn "librptadv_$${name}_adapter.so.1" "$(DESTDIR)$(libdir)/librptadv_$${name}_adapter.so"; \
		install -d "$(DESTDIR)$(prefix)/include/rpt_advanced/$$name"; \
		ln -sfn "../../rptadv-system-$$name/rptadv_$${name}_adapter.h" \
			"$(DESTDIR)$(prefix)/include/rpt_advanced/$$name/rptadv_$${name}_adapter.h"; \
	done

install: standalone-install

standalone-install: standalone-build install-jitter-development install-site-development install-sherpa
	install -d $(DESTDIR)$(prefix)/bin $(DESTDIR)$(libdir) $(DESTDIR)$(prefix)/include
	install -m 0755 $(RUST_OUTPUT)/rpt-advanced $(DESTDIR)$(prefix)/bin/rpt-advanced
	install -m 0755 $(RUST_OUTPUT)/rpt-advanced-cli $(DESTDIR)$(prefix)/bin/rpt-advanced-cli
	install -m 0755 build/librptadv_product.so.3 $(MEDIA_LIBRARIES) \
		$(STANDALONE_LIBRARIES) \
		$(DESTDIR)$(libdir)/
	@set -e; for name in $(NETWORK_ADAPTERS) $(SITE_ADAPTERS); do \
		soname="librptadv_$${name}_adapter.so.1"; \
		ln -sfn "../$$soname" "$(DESTDIR)$(libdir)/$$soname"; \
	done
	ln -sfn librptadv_resolver_adapter.so.1 $(DESTDIR)$(libdir)/librptadv_resolver_adapter.so
	install -d $(DESTDIR)$(prefix)/include/rpt_advanced/resolver
	ln -sfn ../../rptadv-system-resolver/rptadv_resolver_adapter.h $(DESTDIR)$(prefix)/include/rpt_advanced/resolver/rptadv_resolver_adapter.h
	ln -sfn librptadv_product.so.3 $(DESTDIR)$(libdir)/librptadv_product.so
	ln -sfn librptadv_file_adapter.so.2 $(DESTDIR)$(libdir)/librptadv_file_adapter.so
	ln -sfn librptadv_speech_adapter.so.2 $(DESTDIR)$(libdir)/librptadv_speech_adapter.so
	ln -sfn librptadv_control_standalone_adapter.so.1 $(DESTDIR)$(libdir)/librptadv_control_standalone_adapter.so
	install -m 0644 rust/product/include/rptadv_product.h rust/control-abi/include/rptadv_control_adapter.h \
		rust/control-standalone-adapter/include/rptadv_control_standalone_adapter.h $(DESTDIR)$(prefix)/include/
	install -D -m 0644 rust/file-adapter/include/rptadv_file_adapter.h $(DESTDIR)$(prefix)/include/rpt_advanced/file/rptadv_file_adapter.h
	install -D -m 0644 rust/media-support/include/rptadv_media_types.h $(DESTDIR)$(prefix)/include/rpt_advanced/file/rptadv_media_types.h
	install -D -m 0644 rust/speech-adapter/include/rptadv_speech_adapter.h $(DESTDIR)$(prefix)/include/rpt_advanced/speech/rptadv_speech_adapter.h
	install -D -m 0644 rust/media-support/include/rptadv_media_types.h $(DESTDIR)$(prefix)/include/rpt_advanced/speech/rptadv_media_types.h
	@set -e; for file in $(MANUALS); do \
		install -D -m 0644 "$$file" "$(DESTDIR)$(docdir)/$$file"; \
	done
	install -D -m 0644 COPYING $(DESTDIR)$(docdir)/copyright
	install -D -m 0644 examples/rpt_advanced.service.json $(DESTDIR)$(docdir)/examples/rpt_advanced.service.json

install-check: artifacts

# Inspect release ELF composition on the native release build. Coverage stages
# the instrumented binaries and checks the same install inventory and runtime ABI.
coverage-install-check: all product-abi-check

install-check coverage-install-check:
	rm -rf -- $(CURDIR)/build/stage
	$(MAKE) -o rust-build DESTDIR=$(CURDIR)/build/stage prefix=/usr install
	python3 tests/test_rust_product_surface.py --stage build/stage --multiarch $(multiarch)
	python3 tests/test_standalone_service.py
	python3 tests/test_package_combinations.py

# Test hosts must select the same source-built private adapters they exercise.
integration coverage-integration platform-verify platform-release-verify: export RPT_ADVANCED_LIBDIR = $(CURDIR)/build

integration: install-check
coverage-integration: coverage-install-check
integration coverage-integration: site-gpio-check site-hwmon-check
	$(MAKE) REVIEW_PROFILE="$(if $(filter coverage-integration,$@),--release)" integration-standalone

integration-standalone:
	$(TEST_ENV) CC="$(CC)" RPTADV_TEST_OPERATOR_CLI="$(RUST_OUTPUT)/rpt-advanced-cli" \
		python3 $(NATIVE_REVIEW_TEST) "$(CURDIR)/build/rpt-advanced" --cargo "$(CARGO)" $(REVIEW_PROFILE)

dist: | build
	tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner \
		--exclude='__pycache__' --exclude='*.pyc' \
		--exclude='*.profraw' --exclude='*.profdata' \
		--transform='s,^,$(DIST_NAME)/,' -czf build/$(DIST_NAME).tar.gz $(DIST_FILES) $(DIST_EXTRA_FILES)

distcheck: dist
	+@set -e; stage=$$(mktemp -d "$(CURDIR)/build/dist-check.XXXXXX"); \
		trap 'rm -rf -- "$$stage"' EXIT HUP INT TERM; \
		tar -xzf build/$(DIST_NAME).tar.gz -C "$$stage"; \
		RPT_ADVANCED_LIBDIR="$$stage/$(DIST_NAME)/build" \
			$(MAKE) -C "$$stage/$(DIST_NAME)" CARGO_TARGET_DIR="$(abspath $(CARGO_TARGET_DIR))" all install-check product-surface

platform-verify: check install-check integration distcheck
# Opt-in hosted AMD64: coverage owns the complete Rust and managed-review suite.
# Keep the optimized artifact and standalone native checks that it cannot replace.
.PHONY: platform-release-verify
platform-release-verify: sherpa-check jitter-ring-check radio-interlock-check site-gpio-check site-hwmon-check install-check distcheck file-fd-check

ci: quality $(if $(filter x86_64-linux-gnu,$(multiarch)),platform-release-verify,platform-verify)
	@if [ "$(multiarch)" = x86_64-linux-gnu ]; then $(MAKE) coverage; fi

clean:
	rm -rf -- $(CURDIR)/build
	$(CARGO) clean
