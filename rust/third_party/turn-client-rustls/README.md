# Rustls TURN client

This is turn-client-rustls 0.2.0 by Matthew Waters from upstream revision
d1b82526ee4d8ae6eaa109c924534ffd594dc190. The published crate's SHA-256 is
fb2cff58163c6dc31c4daae155581d974623cce39648b4c5cbe594d3cf5c137f.

The local change consumes authenticated TLS records when the TURN state machine
returns an ignored result. A late record during allocation withdrawal can take
this path. The controller's ordinary isolated UDP, TCP, and TLS relay tests
exercise this composition.

Use an upstream release once it contains the fix. The upstream MIT and Apache
license texts are included.
