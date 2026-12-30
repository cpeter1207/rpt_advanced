#!/bin/sh
set -eu
name=rpt-advanced-api
package=$1
test "$(dpkg-deb -f "$package" Package)" = "$name"
test "$(dpkg-deb -f "$package" Version)" = "$(dpkg-parsechangelog -S Version)"
test "$(dpkg-deb -f "$package" Architecture)" = "$(dpkg --print-architecture)"
deps=$(dpkg-deb -f "$package" Depends)
if printf '%s\n' "$deps" | grep -Eq '(^|[,|])[[:space:]]*rpt-advanced([[:space:],:|]|$)'; then
    echo 'API must not depend on its station consumer' >&2
    exit 1
fi
printf '%s\n' "$deps" | grep -Fq 'librptadvcontrollerapi1 (>= 0.1.0~alpha2-1)'
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
dpkg-deb -x "$package" "$stage"
dpkg-deb -e "$package" "$stage/DEBIAN"
grep -Fq 'systemd-sysusers' "$stage/DEBIAN/postinst"
# Debhelper may restore an already enabled unit on upgrade, but must not
# enable a fresh/disabled unit or start it. Never call host service tools.
mkdir "$stage/bin"
cat > "$stage/bin/deb-systemd-helper" <<'EOF'
#!/bin/sh
case "$*" in
    debian-installed\ *) test "$STATE" != fresh ;;
    '--quiet was-enabled '*) test "$STATE" = enabled ;;
    enable\ *) printf '%s\n' enable >> "$ACTIONS" ;;
esac
EOF
cat > "$stage/bin/deb-systemd-invoke" <<'EOF'
#!/bin/sh
printf '%s\n' invoke >> "$ACTIONS"
EOF
cp "$stage/bin/deb-systemd-invoke" "$stage/bin/systemctl"
printf '#!/bin/sh\nexit 0\n' > "$stage/bin/systemd-sysusers"
cp "$stage/bin/systemd-sysusers" "$stage/bin/systemd-tmpfiles"
chmod +x "$stage/bin/"*
# Debian may emit an upgrade-specific stop in preinst even with --no-start.
if [ -f "$stage/DEBIAN/preinst" ] && grep -Eq "(^|[[:space:]])(deb-systemd-invoke|systemctl).*([[:space:]])stop([[:space:]]|$)" "$stage/DEBIAN/preinst"; then
    echo "API package preinst must not stop the running service on upgrade" >&2
    exit 1
fi
for state in fresh disabled enabled; do
    actions="$stage/$state.actions"
    : > "$actions"
    STATE="$state" ACTIONS="$actions" PATH="$stage/bin:$PATH" \
        sh "$stage/DEBIAN/postinst" configure
    expected=
    if [ "$state" = enabled ]; then expected=enable; fi
    if [ "$(cat "$actions")" != "$expected" ]; then
        echo "Unexpected service actions for $state API installation:" >&2
        cat "$actions" >&2
        exit 1
    fi
done
sh tests/installed.sh "$stage"
