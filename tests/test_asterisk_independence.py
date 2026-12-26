#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Enforce ADR 0036's source-level Asterisk and ASL3 dependency boundary.

The check permits public Asterisk APIs and AllStarLink wire-protocol strings,
while preventing portable Rust or the module adapter from importing ASL3
internals. Provider crates must not embed the controller core.
"""

from __future__ import annotations

import re
import tempfile
from pathlib import Path

## @brief Matches one direct C preprocessor include path.
INCLUDE = re.compile(r'^\s*#\s*include\s*[<"]([^">]+)[">]', re.MULTILINE)
## @brief Matches host-framework header path components forbidden to portable source.
FORBIDDEN_PORTABLE_HEADER = re.compile(r"(?:^|/)(?:asterisk|asl3?)(?:/|\.h$)")
## @brief Matches known ASL-private header spellings forbidden to module source.
FORBIDDEN_MODULE_HEADER = re.compile(
    r"(?:^|/)(?:app_rpt\.h|res_usbradio\.h|"
    r"chan_(?:usbradio|simpleusb|voter|echolink|irlp)\.h|"
    r"(?:rpt|xpmr|simpleusb|usbradio|voter|echolink)\.h)$"
)
## @brief Matches direct ASL radio helper code tokens outside literals/comments.
FORBIDDEN_RADIO_SYMBOL = re.compile(r"\bast_radio_[A-Za-z0-9_]*\b")
## @brief Extracts declared optional or required Asterisk module names.
MODULE_DEPENDENCY = re.compile(r'\.(?:optional|required)_modules\s*=\s*"([^"]*)"')
## @brief Matches the ASL module names prohibited from the app-module descriptor.
FORBIDDEN_MODULE_DEPENDENCY = re.compile(
    r"^(?:app_rpt|res_usbradio|chan_(?:usbradio|simpleusb|voter|echolink|irlp))(?:\.so)?$|^asl3(?:_|$)"
)
## @brief Removes C comments and quoted literals before a code-token scan.
NON_CODE = re.compile(
    r"/\*.*?\*/|//[^\n]*|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])*'", re.DOTALL
)
## @brief Removes C comments while retaining quoted include paths.
COMMENTS = re.compile(r"/\*.*?\*/|//[^\n]*", re.DOTALL)
RUST_LINK_ATTRIBUTE = r"#\s*\[\s*link\s*\("
RUST_FFI = re.compile(rf'\bextern\s*"C"|{RUST_LINK_ATTRIBUTE}')
# Exempt the function pointer spelling and detect foreign items at their keyword.
RUST_DYNAMIC_CLIENT_FFI = re.compile(
    rf'\bextern\b(?!\s*"C"\s*fn\s*\()|{RUST_LINK_ATTRIBUTE}'
)
RUST_IMPORT_BLOCK = re.compile(r'\bextern\s*"C"\s*\{([^{}]*)\}', re.DOTALL)
PORTABLE_DESCRIPTOR_CLIENTS = {
    "rust/core/src/audio/tone.rs": "rptadv_tone_descriptor",
    "rust/core/src/audio/morse.rs": "rptadv_morse_descriptor",
    "rust/core/src/audio/dtmf.rs": "rptadv_dtmf_descriptor",
    "rust/core/src/template.rs": "rptadv_template_descriptor",
    "rust/core/src/schedule.rs": "rptadv_schedule_descriptor",
    # The optional recurrence getter is resolved from the schedule DSO at runtime.
    "rust/core/src/schedule/recurrence.rs": None,
}
# The installed media header supplies both descriptor getters through bindgen.
# Core defines callbacks and holds table pointers without declaring foreign items.
CATALOG_PROVIDER = "rust/core/src/messages/provider.rs"
CATALOG_CALLBACKS = {
    "rust/core/src/messages/patterns.rs": "collect",
    "rust/core/src/messages/prewarm.rs": "receive",
    "rust/core/src/messages/projection.rs": "named|empty|binding|rejected",
    CATALOG_PROVIDER: "receive",
}
PORTABLE_CALLBACK_TESTS = {
    "rust/core/src/audio/tone_tests.rs",
    "rust/core/src/audio/morse_tests.rs",
    "rust/core/src/schedule/tests.rs",
}
FORBIDDEN_RUST_ADAPTER = re.compile(
    r"\b(?:ast_radio_[A-Za-z0-9_]*|res_usbradio|app_rpt\.h|"
    r"chan_(?:usbradio|simpleusb|voter|echolink|irlp)\.h|asl3)\b",
    re.IGNORECASE,
)


def c_sources(directory: Path) -> list[Path]:
    """! @brief Return the deterministic C/header scan set below one source directory.
    @param directory Existing checked source directory.
    @return Sorted C and header paths.
    """
    return sorted((*directory.rglob("*.c"), *directory.rglob("*.h")))


def include_paths(source: Path) -> list[str]:
    """! @brief Extract direct header names after excluding C comments.
    @param source C or header source file.
    @return Include path spelling from each preprocessor include directive.
    """
    return INCLUDE.findall(COMMENTS.sub("", source.read_text(encoding="utf-8")))


def code_only(source: Path) -> str:
    """! @brief Remove C comments and quoted literals before a symbol-token scan.
    @param source C or header source file.
    @return Remaining source text, sufficient for this exact token policy.
    """
    return NON_CODE.sub("", source.read_text(encoding="utf-8"))


def check_portable_source(root: Path) -> list[str]:
    """! @brief Reject host/ASL header imports from portable controller source.
    @param root Synthetic or repository root containing @c src.
    @return Complete deterministic violation descriptions.
    """
    violations: list[str] = []
    for source in c_sources(root / "src"):
        for header in include_paths(source):
            if FORBIDDEN_PORTABLE_HEADER.search(
                header
            ) or FORBIDDEN_MODULE_HEADER.search(header):
                violations.append(
                    f"{source.relative_to(root)} imports host header {header}"
                )
    return violations


def check_module_source(root: Path) -> list[str]:
    """! @brief Reject direct ASL-private dependencies from the Asterisk adapter source.
    @param root Synthetic or repository root containing @c module.
    @return Complete deterministic violation descriptions.
    """
    violations: list[str] = []
    for source in c_sources(root / "module"):
        for header in include_paths(source):
            if FORBIDDEN_MODULE_HEADER.search(header):
                violations.append(
                    f"{source.relative_to(root)} imports ASL-private header {header}"
                )
        if FORBIDDEN_RADIO_SYMBOL.search(code_only(source)):
            violations.append(f"{source.relative_to(root)} uses ast_radio_* helper")
    candidates = (
        root / "module" / "app_rpt_advanced_loader.c",
        root / "module" / "app_rpt_advanced.c",
    )
    descriptor = next((path for path in candidates if path.exists()), None)
    if descriptor is not None:
        for dependency in MODULE_DEPENDENCY.findall(
            descriptor.read_text(encoding="utf-8")
        ):
            for name in dependency.split(","):
                if FORBIDDEN_MODULE_DEPENDENCY.search(name.strip()):
                    violations.append(
                        f"{descriptor.relative_to(root)} requires ASL module {name.strip()}"
                    )
    return violations


def check_rust_source(root: Path) -> list[str]:
    """Permit only released portable descriptors, never host or arbitrary core FFI."""
    violations: list[str] = []
    core = root / "rust" / "core"
    if core.exists():
        for source in sorted((core / "src").rglob("*.rs")):
            relative = source.relative_to(root).as_posix()
            contents = source.read_text(encoding="utf-8")
            callbacks = CATALOG_CALLBACKS.get(relative)
            allowed = (
                relative in PORTABLE_DESCRIPTOR_CLIENTS
                or relative in PORTABLE_CALLBACK_TESTS
                or callbacks is not None
            )
            if allowed and FORBIDDEN_RUST_ADAPTER.search(NON_CODE.sub("", contents)):
                violations.append(f"{relative} imports host API")
            if not allowed:
                if RUST_FFI.search(contents):
                    violations.append(f"{relative} imports a C ABI")
                continue
            if callbacks is not None:
                remaining = re.sub(
                    rf'\bunsafe\s+extern\s*"C"\s+fn\s+(?:{callbacks})\s*\(',
                    "",
                    contents,
                )
                if relative == CATALOG_PROVIDER:
                    remaining = re.sub(
                        r"\btype\s+(Release|Format)\s*=\s*"
                        r'unsafe\s+extern\s*"C"\s+fn\s*\(',
                        "",
                        remaining,
                    )
                if re.search(rf"\bextern\b|{RUST_LINK_ATTRIBUTE}", remaining):
                    violations.append(f"{relative} imports a C ABI")
                continue
            expected = PORTABLE_DESCRIPTOR_CLIENTS.get(relative)
            if relative in PORTABLE_DESCRIPTOR_CLIENTS and expected is None:
                if RUST_DYNAMIC_CLIENT_FFI.search(contents):
                    violations.append(f"{relative} imports a C ABI")
                continue
            for body in RUST_IMPORT_BLOCK.findall(contents):
                declaration = (
                    rf"\s*fn\s+{expected}\s*\(\s*\)\s*"
                    r"(?:->\s*\*const\s+[A-Za-z_][A-Za-z0-9_]*)?\s*;\s*"
                    if expected
                    else ""
                )
                if not expected or re.fullmatch(declaration, body) is None:
                    violations.append(f"{relative} imports a C ABI")
            if re.search(RUST_LINK_ATTRIBUTE, contents):
                violations.append(f"{relative} imports a C ABI")
        manifest = (core / "Cargo.toml").read_text(encoding="utf-8")
        if FORBIDDEN_RUST_ADAPTER.search(manifest):
            violations.append("rust/core/Cargo.toml imports a host dependency")

    for name in ("asterisk", "control-asterisk-adapter"):
        crate = root / "rust" / name
        if not crate.exists():
            continue
        for source in sorted((*crate.rglob("*.rs"), *crate.rglob("*.h"))):
            if FORBIDDEN_RUST_ADAPTER.search(source.read_text(encoding="utf-8")):
                violations.append(f"{source.relative_to(root)} imports ASL-private API")

    for name in (
        "file-adapter",
        "speech-adapter",
        "control-asterisk-adapter",
        "asterisk",
        "standalone",
    ):
        manifest = root / "rust" / name / "Cargo.toml"
        if not manifest.exists():
            continue
        production = manifest.read_text(encoding="utf-8").split(
            "[dev-dependencies]", maxsplit=1
        )[0]
        if "rpt-advanced-core" in production:
            violations.append(f"{manifest.relative_to(root)} embeds controller core")
    return violations


def check_tree(root: Path) -> None:
    """! @brief Assert that one source tree satisfies the checked ADR 0036 boundaries.
    @param root Repository or synthetic root to check.
    @return None; raises only for a boundary violation.
    @exception AssertionError When one direct forbidden dependency is found.
    """
    violations = (
        check_portable_source(root)
        + check_module_source(root)
        + check_rust_source(root)
    )
    assert not violations, "\n".join(violations)


def write(root: Path, relative: str, contents: str) -> None:
    """! @brief Create one UTF-8 synthetic source fixture.
    @param root Temporary fixture root.
    @param relative Path below @p root.
    @param contents Complete file contents.
    @return None after the fixture file is written.
    """
    destination = root / relative
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_text(contents, encoding="utf-8")


def expect_violation(root: Path, expected: str) -> None:
    """! @brief Assert that a synthetic tree rejects one intended dependency.
    @param root Temporary fixture root.
    @param expected Distinct expected diagnostic fragment.
    @return None after the expected rejection is observed.
    """
    try:
        check_tree(root)
    except AssertionError as error:
        assert expected in str(error), error
    else:
        raise AssertionError(f"expected {expected}")


def verify_examples() -> None:
    """! @brief Cover accepted public-Asterisk/wire cases and every forbidden category.

    The accepted fixture intentionally uses @c AST_CONTROL_RADIO_KEY and an
    @c app_rpt wire-protocol string, proving that the policy is not a broad
    token ban. Each rejection fixture changes one checked category only.
    @return None after every representative policy case is checked.
    """
    with tempfile.TemporaryDirectory(prefix="rpt-advanced-adr0036-") as temporary:
        root = Path(temporary)
        write(
            root,
            "src/controller.c",
            '/* #include <asterisk/channel.h> */\n#include "controller.h"\n',
        )
        write(
            root,
            "module/adapter.c",
            '#include "app_rpt_advanced.h"\n'
            '#include "chan_usbradioplus.h"\n'
            "#include <asterisk/channel.h>\n"
            'const char *wire = "app_rpt L";\n'
            "int key = AST_CONTROL_RADIO_KEY;\n",
        )
        write(
            root,
            "module/app_rpt_advanced.c",
            "#include <asterisk/module.h>\n"
            'struct descriptor value = {.optional_modules = "chan_usbradioplus"};\n',
        )
        write(root, "rust/core/Cargo.toml", "[dependencies]\nrtrb = '1'\n")
        for name in ("tone", "morse", "dtmf"):
            write(
                root,
                f"rust/core/src/audio/{name}.rs",
                f'unsafe extern "C" {{ fn rptadv_{name}_descriptor(); }}\n',
            )
        write(
            root,
            "rust/core/src/template.rs",
            'unsafe extern "C" { fn rptadv_template_descriptor(); }\n',
        )
        write(
            root,
            "rust/core/src/schedule.rs",
            'unsafe extern "C" { fn rptadv_schedule_descriptor(); }\n',
        )
        recurrence = "rust/core/src/schedule/recurrence.rs"
        getter_type = (
            'type RecurrenceGetter = unsafe extern "C" fn() -> *const Descriptor;\n'
        )
        write(root, recurrence, getter_type)

        # These are local callbacks and table entries supplied by the media SDK.
        messages = "rust/core/src/messages"
        provider = f"{messages}/provider.rs"
        callbacks = (
            'type Release = unsafe extern "C" fn(*mut c_void);\n'
            'type Format = unsafe extern "C" fn() -> i32;\n'
            'unsafe extern "C" fn receive() {}\n'
        )
        write(root, provider, callbacks)
        write(root, f"{messages}/patterns.rs", 'unsafe extern "C" fn collect() {}\n')
        write(root, f"{messages}/prewarm.rs", 'unsafe extern "C" fn receive() {}\n')
        write(root, f"{messages}/projection.rs", 'unsafe extern "C" fn named() {}\n')
        check_tree(root)
        for addition, diagnostic in (
            ('unsafe extern "C" { fn receive(); }\n', "imports a C ABI"),
            ('unsafe extern "C" fn unrelated() {}\n', "imports a C ABI"),
            ('type Other = unsafe extern "C" fn();\n', "imports a C ABI"),
            ('unsafe extern "C" /* tag */ { fn arbitrary(); }\n', "imports a C ABI"),
            ('#[link(name = "host")]\n', "imports a C ABI"),
            ("fn radio() { ast_radio_get_state(); }\n", "imports host API"),
        ):
            write(root, provider, callbacks + addition)
            expect_violation(root, f"{provider} {diagnostic}")
        write(root, provider, callbacks)
        for name in ("tone_tests", "morse_tests"):
            write(
                root,
                f"rust/core/src/audio/{name}.rs",
                'unsafe extern "C" fn fake_callback() {}\n',
            )
        check_tree(root)

        write(root, "src/controller.c", "#include <asterisk/channel.h>\n")
        expect_violation(root, "imports host header")
        write(root, "src/controller.c", "#include <asterisk.h>\n")
        expect_violation(root, "imports host header")
        write(root, "src/controller.c", '#include "app_rpt.h"\n')
        expect_violation(root, "imports host header")
        write(root, "src/controller.c", '#include "controller.h"\n')

        write(root, "module/adapter.c", '#include "res_usbradio.h"\n')
        expect_violation(root, "imports ASL-private header")
        write(root, "module/adapter.c", "int value = ast_radio_get_state();\n")
        expect_violation(root, "uses ast_radio_*")
        write(root, "module/adapter.c", "#include <asterisk/channel.h>\n")

        write(
            root,
            "module/app_rpt_advanced.c",
            'struct descriptor value = {.optional_modules = "res_usbradio"};\n',
        )
        expect_violation(root, "requires ASL module")

        write(root, "module/app_rpt_advanced.c", "")
        write(root, "rust/core/Cargo.toml", "[dependencies]\nrtrb = '1'\n")
        write(root, "rust/core/src/lib.rs", 'extern "C" { fn host(); }\n')
        expect_violation(root, "imports a C ABI")
        write(root, "rust/core/src/lib.rs", "pub fn portable() {}\n")

        write(
            root,
            "rust/core/src/audio/tone.rs",
            'unsafe extern "C" { fn arbitrary(); }\n',
        )
        expect_violation(root, "imports a C ABI")
        write(
            root,
            "rust/core/src/audio/tone.rs",
            'unsafe extern "C" { fn ast_radio_get_state(); }\n',
        )
        expect_violation(root, "imports host API")
        write(root, "rust/core/src/audio/tone.rs", '#[link(name = "host")]\n')
        expect_violation(root, "imports a C ABI")
        write(
            root,
            "rust/core/src/audio/tone.rs",
            'unsafe extern "C" { fn rptadv_tone_descriptor(); }\n',
        )
        write(
            root,
            "rust/core/src/audio/tone_tests.rs",
            'extern "C" { fn arbitrary(); }\n',
        )
        expect_violation(root, "imports a C ABI")
        write(
            root,
            "rust/core/src/audio/tone_tests.rs",
            'unsafe extern "C" fn fake_callback() {}\n',
        )
        write(
            root, "rust/core/src/template.rs", 'unsafe extern "C" { fn arbitrary(); }\n'
        )
        expect_violation(root, "imports a C ABI")
        write(
            root,
            "rust/core/src/template.rs",
            'unsafe extern "C" { fn rptadv_template_descriptor(); }\n',
        )
        write(
            root, "rust/core/src/schedule.rs", 'unsafe extern "C" { fn arbitrary(); }\n'
        )
        expect_violation(root, "imports a C ABI")
        write(
            root,
            "rust/core/src/schedule.rs",
            'unsafe extern "C" { fn rptadv_schedule_descriptor(); }\n',
        )
        write(
            root, "rust/core/src/schedule/tests.rs", 'extern "C" { fn arbitrary(); }\n'
        )
        expect_violation(root, "imports a C ABI")
        write(
            root,
            "rust/core/src/schedule/tests.rs",
            'unsafe extern "C" fn fake_callback() {}\n',
        )

        for addition, diagnostic in (
            ("fn radio() { ast_radio_get_state(); }\n", "imports host API"),
            (
                'unsafe extern "C" { fn rptadv_recurrence_descriptor(); }\n',
                "imports a C ABI",
            ),
            (
                'unsafe extern "C" /* getter */ { fn rptadv_recurrence_descriptor(); }\n',
                "imports a C ABI",
            ),
            (
                'unsafe extern "C" { #[doc = "{}"] fn arbitrary(); }\n',
                "imports a C ABI",
            ),
            ('#[link(name = "rptadvschedule")]\n', "imports a C ABI"),
        ):
            write(root, recurrence, getter_type + addition)
            expect_violation(root, f"{recurrence} {diagnostic}")
        write(root, recurrence, getter_type)

        write(
            root,
            "rust/file-adapter/Cargo.toml",
            "[dependencies]\nrpt-advanced-core = { path = '../core' }\n",
        )
        expect_violation(root, "embeds controller core")
        write(
            root,
            "rust/file-adapter/Cargo.toml",
            "[dependencies]\nlibc = '1'\n"
            "[dev-dependencies]\nrpt-advanced-core = { path = '../core' }\n",
        )
        check_tree(root)

        for name in ("standalone", "asterisk"):
            write(
                root,
                f"rust/{name}/Cargo.toml",
                "[dependencies]\nrpt-advanced-core = { path = '../core' }\n",
            )
            expect_violation(root, "embeds controller core")
            write(
                root,
                f"rust/{name}/Cargo.toml",
                "[dependencies]\nlibc = '1'\n"
                "[dev-dependencies]\nrpt-advanced-core = { path = '../core' }\n",
            )
            check_tree(root)

        write(root, "rust/asterisk/src/lib.rs", "fn bad() { res_usbradio(); }\n")
        expect_violation(root, "imports ASL-private API")


def main() -> None:
    """! @brief Run self-tests before checking the actual repository source tree.
    @return None; an assertion reports a boundary violation.
    """
    verify_examples()
    check_tree(Path(__file__).resolve().parents[1])
    print("ADR 0036 Asterisk/ASL3 source-boundary checks passed")


if __name__ == "__main__":
    main()
