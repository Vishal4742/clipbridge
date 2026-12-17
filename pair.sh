#!/bin/sh
set -eu
case "$1" in
  mac|windows) ;;
  *) echo "Run pair.sh mac or pair.sh windows in the app data directory." >&2; exit 1 ;;
esac
umask 077
export MSYS_NO_PATHCONV=1
if [ ! -f private.der ]; then
  openssl genpkey -algorithm ED25519 -outform DER -out private.der
fi
if [ ! -f public.der ]; then
  openssl req -x509 -keyform DER -key private.der -outform DER -out public.der -days 3650 \
    -subj "/CN=$1.clipbridge.local" -addext "subjectAltName=DNS:$1.clipbridge.local" \
    -addext "basicConstraints=critical,CA:FALSE" -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=serverAuth,clientAuth"
fi
openssl x509 -inform DER -in public.der -noout -subject -fingerprint -sha256
