#!/bin/sh
set -eu
stage=$1
service=rpt-advanced-api
test -x "$stage/usr/bin/$service"
unit="$stage/usr/lib/systemd/system/$service.service"
test -f "$stage/usr/lib/sysusers.d/$service.conf"
test -f "$stage/usr/lib/tmpfiles.d/$service.conf"
grep -Fx 'User=rpt-advanced-api' "$unit"
grep -Fx 'WatchdogSec=20s' "$unit"
grep -Fx 'ConditionPathExists=/etc/rpt_advanced/rpt_advanced.service.json' "$unit"
grep -Fx 'After=rpt-advanced.service' "$unit"
grep -Fx 'LoadCredential=rpt-advanced.tls.api-profile:/etc/rpt_advanced/rpt_advanced.service.json' "$unit"
if grep -Fq '/etc/rpt_advanced/external-api' "$unit"; then
    exit 1
fi
grep -Fx 'ExecStart=/usr/bin/rpt-advanced-api' "$unit"
test ! -e "$stage/etc/rpt_advanced/external-api"
test ! -e "$stage/etc/systemd/system/rpt-advanced.service.d"
if grep -E 'rpt-advanced\.aead|ImportCredential|PartOf=|BindsTo=|Requires=' "$unit"; then
    exit 1
fi
readelf -d "$stage/usr/bin/$service" | grep -Fq '[librptadvcontrollerapi.so.1]'
if readelf -d "$stage/usr/bin/$service" | grep -E 'librptadv_product|libusbradioplus'; then
    exit 1
fi
