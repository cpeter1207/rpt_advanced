#!/bin/sh
# Generate throwaway credentials for the loopback rustls and reverse-proxy tests.
set -eu
umask 077
cd "$1"
for ca in client backend foreign; do
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -keyout "$ca.key" -out "$ca.pem" -days 2 -subj "/CN=$ca CA" \
        -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign
done
issue() {
    name=$1 ca=$2 purpose=$3 days=$4
    openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -keyout "$name.key" -out leaf.csr -subj "/CN=$name"
    dns=localhost
    if [ "$name" = appliance ]; then dns=management.rpt-advanced.invalid; fi
    printf '%s\n' basicConstraints=critical,CA:FALSE keyUsage=critical,digitalSignature \
        "extendedKeyUsage=$purpose" "subjectAltName=DNS:$dns" > leaf.ext
    case "$days" in
        expired) set -- -not_before 20200101000000Z -not_after 20210101000000Z ;;
        *) set -- -days "$days" ;;
    esac
    openssl x509 -req -in leaf.csr -CA "$ca.pem" -CAkey "$ca.key" \
        -CAcreateserial -out "$name.pem" "$@" -extfile leaf.ext
}
issue server backend serverAuth 2
issue appliance backend serverAuth 2
for client in cli nginx; do issue "$client" client clientAuth 1; done
issue expired client clientAuth expired
issue wrong client serverAuth 1
issue stranger foreign clientAuth 1
for name in client backend server nginx; do
    openssl x509 -in "$name.pem" -outform DER -out "$name.der"
done
openssl pkcs8 -topk8 -nocrypt -in server.key -outform DER -out rpt-advanced.management.server-key
cp server.der rpt-advanced.management.server-cert
cp client.der rpt-advanced.management.client-ca
cp nginx.der rpt-advanced.management.proxy-cert
