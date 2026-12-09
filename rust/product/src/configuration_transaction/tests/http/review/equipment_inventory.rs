//! Discovered radio interface pins reflect the shared device's configured wiring.
use super::*;

pub(super) fn read(client: &Client<'_>) {
    let site = client.get(SITE_PATH);
    assert_eq!(site.code, 200, "{}", site.body);
    let collection = site.body["_links"]["rpt:devices"]["href"].as_str().unwrap();
    let discovered = || {
        let reply = client.get(collection);
        assert_eq!(reply.code, 200, "{}", reply.body);
        reply.body["discovered"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["type"] == "sound_chip_gpio" && row["device"] == "3-1")
            .expect("the fixture GPIO provider must advertise radio interface 3-1")
            .clone()
    };
    let pins = |numbers: &[u8]| {
        json!(
            numbers
                .iter()
                .map(|n| json!({"pin": n.to_string(), "directions": ["input", "output"]}))
                .collect::<Vec<_>>()
        )
    };
    let default = discovered();
    assert_eq!(default["available"], true);
    assert_eq!(default["pins"], pins(&[1, 2, 4, 5, 6, 7, 8]));

    let created = edit(
        client,
        "POST",
        collection,
        json!({
            "key":"sound_chip_gpio:3-1",
            "configuration":{"type":"sound_chip_gpio","device":"3-1","wiring_profile":"sphusb"}
        }),
    );
    assert_eq!(discovered()["pins"], pins(&[1]));
    let path = &created.headers["location"];
    edit(
        client,
        "PATCH",
        path,
        json!([{"op":"add","path":"/configuration/clip_led_pin","value":1}]),
    );
    let configured = client.get(&effective(path));
    assert_eq!(configured.code, 200, "{}", configured.body);
    assert_eq!(configured.body["effective"]["wiring_profile"], "sphusb");
    assert_eq!(configured.body["effective"]["clip_led_pin"], 1);
    assert_eq!(discovered()["pins"], json!([]));
}
