#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Install only signed, released ABI providers inside project test containers.
set -eu
export LC_ALL=C
mode=${1:-all}
case $mode in
    schedule) set -- librptadvschedule-dev ;;
    nginx) set -- rpt-advanced nginx ;;
    all) set -- librptadvschedule-dev librptadv-product3 ;;
    *) echo 'Usage: sh tests/prepare.sh [schedule|nginx]' >&2; exit 2 ;;
esac

installed() {
    version=$(dpkg-query -W -f='${db:Status-Status} ${Version}' "$1" 2>/dev/null) || return 1
    case $version in
        installed\ *) dpkg --compare-versions "${version#installed }" ge "$2" ;;
        *) return 1 ;;
    esac
}

ready() {
    installed librptadvschedule-dev 0.1.0~alpha3-1 &&
        installed librptadvschedule1 0.1.0~alpha3-1 &&
        { [ "$#" = 1 ] || installed librptadv-product3 0.1.0~alpha29-1; }
}

if [ "$mode" != nginx ] && ready "$@"; then exit 0; fi

isolated() {
    case ${RPTADV_QUALITY_IMAGE:-} in
        ghcr.io/cpeter1207/rpt-advanced-quality-debian13*@sha256:*|shared-quality:local) ;;
        *) return 1 ;;
    esac
    case $(pwd -P) in /workspace|/workspace/*) ;; *) return 1 ;; esac
    [ "$(id -u)" = 0 ] && grep -qx VERSION_CODENAME=trixie /etc/os-release &&
        { [ -f /.dockerenv ] || [ -f /run/.containerenv ]; } &&
        [ ! -d /run/systemd/system ] && [ ! -e /dev/snd ] &&
        [ ! -e /dev/bus/usb ] && [ ! -S /var/run/docker.sock ]
}

if ! isolated; then
    echo "Missing signed Debian 13 build dependencies: $*. Automatic installation requires the labeled project launcher." >&2
    exit 1
fi

# Follow the pinned archive and per-run APT source policy of install-shared-dependencies.
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
chmod 0755 "$work"
mkdir -m 0700 "$work/gnupg"
mkdir -p "$work/lists" "$work/cache/archives/partial"
key=usbradioplus-archive-keyring.gpg
case ${RPTADV_SIGNED_SNAPSHOT:-} in
    '')
        debian=https://deb.debian.org/debian
        repo=https://cpeter1207.github.io/USBRadioPlus
        curl --fail --silent --show-error --location --retry 3 --retry-all-errors \
            --proto '=https' --proto-redir '=https' -o "$work/key.gpg" "$repo/$key"
        ;;
    /workspace/.work/*)
        case $RPTADV_SIGNED_SNAPSHOT in *[!a-zA-Z0-9./_~-]*) exit 2 ;; esac
        test "$(realpath -e "$RPTADV_SIGNED_SNAPSHOT")" = "$RPTADV_SIGNED_SNAPSHOT"
        repo="file:$RPTADV_SIGNED_SNAPSHOT"
        debian="$repo/debian"
        cp -- "$RPTADV_SIGNED_SNAPSHOT/$key" "$work/key.gpg"
        ;;
    *) exit 2 ;;
esac
fingerprint=$(gpg --homedir "$work/gnupg" --batch --quiet --show-keys --with-colons "$work/key.gpg" |
    awk -F: '$1 == "pub" { primary = 1; next }
        $1 == "fpr" && primary { print $10; primary = 0 }')
test "$fingerprint" = A0D5A79E0F5C45E9E63679950951502BAC795E55
printf 'deb [signed-by=%s] %s trixie main\n' "$work/key.gpg" "$repo" >"$work/sources.list"
if [ "$mode" = nginx ]; then
    printf 'deb [signed-by=/usr/share/keyrings/debian-archive-keyring.gpg] %s trixie main\n' \
        "$debian" >>"$work/sources.list"
fi
apt() {
    DEBIAN_FRONTEND=noninteractive apt-get \
        -o "Dir::Etc::sourcelist=$work/sources.list" -o Dir::Etc::sourceparts=- \
        -o "Dir::State::lists=$work/lists" -o "Dir::Cache=$work/cache" \
        -o Acquire::Retries=3 -o Acquire::Languages=none -o Acquire::https::No-Cache=true \
        -o Acquire::AllowInsecureRepositories=false -o APT::Get::AllowUnauthenticated=false "$@"
}
apt --error-on=any update
if [ "$mode" = nginx ]; then
    # Extract only test inputs. Never install the controller or enable nginx.
    command -v openssl >/dev/null
    mkdir -p build/ingress/controller build/ingress/nginx
    (cd "$work" && apt download "$@")
    version=$(dpkg-deb --field "$work"/rpt-advanced_*.deb Version)
    dpkg --compare-versions "$version" ge 0.1.0~alpha29-1
    dpkg-deb --fsys-tarfile "$work"/rpt-advanced_*.deb |
        tar -xf - -C build/ingress/controller ./usr/share/rpt-advanced/nginx/
    dpkg-deb --fsys-tarfile "$work"/nginx_*.deb |
        tar -xf - -C build/ingress/nginx ./usr/sbin/nginx
    build/ingress/nginx/usr/sbin/nginx -v
else
    apt --no-remove --no-install-recommends -y install "$@"
    ready "$@"
fi
