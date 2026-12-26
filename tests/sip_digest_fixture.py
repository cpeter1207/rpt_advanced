"""Verify synthetic registrar credentials for the Product native review."""

import hashlib
import re


def digest_ok(header, method, identity, realm="fixture"):
    # Match only the synthetic credential; never print an auth header on failure.
    fields = {
        key: quoted or token
        for key, quoted, token in re.findall(r'(\w+)=(?:"([^"]*)"|([^, ]+))', header)
    }

    def md5(text):
        return hashlib.md5(text.encode(), usedforsecurity=False).hexdigest()

    first = md5(f"{identity[0]}:{realm}:{identity[1]}")
    last = md5(f"{method}:{fields.get('uri', '')}")
    if fields.get("qop"):
        value = f"{first}:fixture-nonce:{fields['nc']}:{fields['cnonce']}:auth:{last}"
    else:
        value = f"{first}:fixture-nonce:{last}"
    return (
        fields.get("username") == identity[0]
        and fields.get("realm") == realm
        and fields.get("response") == md5(value)
    )
