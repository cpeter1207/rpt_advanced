# syntax=docker/dockerfile:1.7
ARG BASE_IMAGE=ghcr.io/cpeter1207/rpt-advanced-quality-debian13:latest
FROM ${BASE_IMAGE}

# Use a single authenticated index for the header and SONAME at build and release.
RUN <<'APT'
#!/bin/bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update --error-on=any
apt-get install -y --no-install-recommends \
    ca-certificates curl gpg openssl
temporary=$(mktemp -d)
trap 'rm -rf "$temporary"' EXIT
chmod 0755 "$temporary"
cd "$temporary"
repository=https://cpeter1207.github.io/USBRadioPlus
curl --fail --location --silent --show-error --retry 3 --retry-all-errors \
    "$repository/usbradioplus-archive-keyring.gpg" --output key.gpg
fingerprints=$(gpg --batch --quiet --show-keys --with-colons key.gpg |
    awk -F: '$1 == "pub" { primary = 1; next }
        $1 == "fpr" && primary { print $10; primary = 0 }')
test "$fingerprints" = A0D5A79E0F5C45E9E63679950951502BAC795E55
printf 'deb [signed-by=%s] %s trixie main\n' "$temporary/key.gpg" "$repository" > sources.list
mkdir lists
options=(-o "Dir::Etc::sourcelist=$temporary/sources.list"
    -o Dir::Etc::sourceparts=- -o "Dir::State::lists=$temporary/lists"
    -o Acquire::http::No-Cache=true -o Acquire::https::No-Cache=true)
apt-get "${options[@]}" update --error-on=any
apt-get "${options[@]}" -o APT::Get::AllowUnauthenticated=false download \
    librptadvcontrollerapi1 librptadvcontrollerapi-dev
apt-get install -y --no-install-recommends ./*.deb
version() { dpkg-query -W -f='${Version}' "$1"; }
test "$(version librptadvcontrollerapi-dev)" = "$(version librptadvcontrollerapi1)"
dpkg --compare-versions "$(version librptadvcontrollerapi1)" ge 0.1.0~alpha2-1
test -r /usr/include/rptadvcontrollerapi/rptadvcontrollerapi.h
rm -rf /var/lib/apt/lists/*
APT

# Exercise real startup account resolution without installing a station package.
RUN getent passwd rpt-advanced >/dev/null || \
    useradd --system --no-create-home --shell /usr/sbin/nologin rpt-advanced
ENV RPT_ADVANCED_TEST_STATION_ACCOUNT=1
