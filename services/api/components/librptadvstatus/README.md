# Controller status queries

`librptadvstatus1` provides the v1 snapshot selector, live subscription
selector and capability profiles. It owns no station, session or hardware.
Use `librptadvstatus-dev` and `pkg-config --cflags --libs rptadvstatus` for
dynamic linking. See [QUALITY.md](QUALITY.md) for package and test gates.

Call `rptadv_status_descriptor_v1` and verify the version, size and both
entry points. Pass a query without the leading question mark to the
snapshot or stream operation. The result has four fields.

* `selection` contains the scope and ordered, deduplicated ports and topics.
* `query` is its canonical selector without continuation or meter rate.
* `page` is a cursor UUID and positive index in a two-element array, or null.
* `meter_hz` is the negotiated stream rate for a meter subscription, or null.

Use the two profile operations with an empty input for HAL and OpenAPI.
Release each successful document once. No pointer may outlive its owner
or the loaded library. Invalid input returns -1 without a document. The
caller remains responsible for authentication, authorization, HTTP limits,
generation control, live observations and continuation ownership.

The parser, profile, rate policy and three original tests come from
[`rpt_advanced` at 5751f384](https://github.com/cpeter1207/rpt_advanced/tree/5751f384/rust/product/src/management).
UUIDs cross the interface in canonical text form. Station-side identifiers
and Rust objects remain private to the consumer.
