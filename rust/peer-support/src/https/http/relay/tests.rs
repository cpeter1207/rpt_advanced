//! The station must see the exact admitted bytes and identity, even over IPC.
use super::*;
use hyper::header::{ETAG, IF_MATCH};

fn input() -> HttpInput {
    let mut headers = HeaderMap::new();
    headers.append(
        header::CONTENT_TYPE,
        "application/json-patch+json".parse().unwrap(),
    );
    headers.append(IF_MATCH, "\"r1\"".parse().unwrap());
    headers.append(IF_MATCH, "\"r2\"".parse().unwrap());
    HttpInput {
        method: Method::PATCH,
        target: "/api/v1/config/?t=%2F".parse().unwrap(),
        headers,
        body: RequestBody(Zeroizing::new(vec![0, 1, 2, 128, 255])),
        browser_principal: Some(BrowserPrincipal {
            issuer: "https://accounts.example".into(),
            subject: "subject".into(),
            username: Some("operator".into()),
        }),
        api_credential: None,
        status_upgrade: false,
        projection: false,
    }
}

fn transfer(value: HttpInput) -> Result<HttpInput, StatusCode> {
    let frame = serde_json::to_vec(&Call::from(value)).unwrap();
    serde_json::from_slice::<Call>(&frame).unwrap().admit()
}

#[test]
fn preserves_body_conditions_actor_and_response() {
    let old = input();
    let new = transfer(input()).unwrap();
    assert_eq!(old.target, new.target);
    assert_eq!(old.method, new.method);
    assert_eq!(old.body.as_bytes(), new.body.as_bytes());
    assert_eq!(old.headers, new.headers);
    assert_eq!(old.browser_principal, new.browser_principal);
    let response = Response::builder()
        .status(412)
        .header(ETAG, "\"r3\"")
        .body(vec![0, 128, 255])
        .unwrap();
    let bytes = serde_json::to_vec(&Reply::from(response)).unwrap();
    let restored = serde_json::from_slice::<Reply>(&bytes)
        .unwrap()
        .restore()
        .unwrap();
    assert_eq!(restored.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(restored.headers()[ETAG], "\"r3\"");
    assert_eq!(restored.body(), &[0, 128, 255]);
}

#[test]
fn keeps_machine_and_browser_credentials_exclusive() {
    let mut request = input();
    request.api_credential = Some(Zeroizing::new("rptadv_test".to_owned()));
    assert!(transfer(request).is_err());
    let mut request = input();
    request.browser_principal = None;
    request.api_credential = Some(Zeroizing::new("rptadv_test".to_owned()));
    let result = transfer(request).unwrap();
    assert!(result.browser_principal.is_none());
    assert_eq!(result.api_credential.unwrap().as_str(), "rptadv_test");
}

#[test]
fn rejects_malformed_envelopes_and_unadmitted_headers() {
    let json = serde_json::to_string(&Call::from(input())).unwrap();
    for extra in [r#""method":"DELETE""#, r#""actor":"root""#] {
        assert!(serde_json::from_str::<Call>(&format!("{{{extra},{}", &json[1..])).is_err());
    }
    let mut untrusted = input();
    untrusted
        .headers
        .append(header::AUTHORIZATION, "Bearer secret".parse().unwrap());
    assert!(transfer(untrusted).is_err());
    let mut call = Call::from(input());
    call.target = "https://external.invalid/".into();
    assert!(call.admit().is_err());
    let mut call = Call::from(input());
    call.body = Zeroizing::new("!".to_string());
    assert!(call.admit().is_err());
}

#[test]
fn matches_https_limits_and_upgrade_selection() {
    let mut request = input();
    request.body = RequestBody(Zeroizing::new(vec![0; BODY_BYTES + 1]));
    assert!(transfer(request).is_err());
    let mut announcement = input();
    announcement.method = Method::POST;
    announcement.target = "/api/v1/voice-messaging/announcements/".parse().unwrap();
    announcement.headers.insert(
        header::CONTENT_TYPE,
        "application/hal+json".parse().unwrap(),
    );
    announcement.body = RequestBody(Zeroizing::new(vec![0; ANNOUNCEMENT_BODY_BYTES]));
    assert_eq!(
        transfer(announcement).unwrap().body.as_bytes().len(),
        ANNOUNCEMENT_BODY_BYTES
    );
    let mut offer = input();
    offer.status_upgrade = true;
    assert!(transfer(offer).is_err());
    let mut stream = input();
    stream.method = Method::GET;
    stream.body = RequestBody(Zeroizing::new(Vec::new()));
    stream.target = "/api/v1/status/stream/".parse().unwrap();
    stream.status_upgrade = true;
    assert!(transfer(stream).unwrap().status_upgrade);
}

#[test]
fn reply_size_and_header_count_are_bounded_in_both_directions() {
    let headers = vec![("etag".into(), STANDARD.encode("tag")); HEADERS + 1];
    assert_eq!(
        decode_headers(headers).unwrap_err(),
        StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE
    );
    let reply = Reply::from(Response::new(vec![0; RESPONSE_BYTES + 1]));
    assert_eq!(reply.restore().unwrap_err(), StatusCode::BAD_GATEWAY);
    let mut offer = input();
    offer.method = Method::GET;
    offer.status_upgrade = true;
    assert!(transfer(offer).is_err());
    let mut ordinary = input();
    ordinary.method = Method::POST;
    ordinary.headers.insert(
        header::CONTENT_TYPE,
        "application/hal+json".parse().unwrap(),
    );
    assert!(transfer(ordinary).is_ok());
}

#[tokio::test]
async fn a_control_call_cannot_be_promoted_to_a_subscription_by_the_peer() {
    let uid = rptadv_station_ipc::service_uid();
    let (one, two) = UnixStream::pair().unwrap();
    let (api, station) = tokio::join!(Link::connect(one, uid, None), Link::negotiate(two, uid));
    let mut station = station.unwrap();
    let mut api = Peer(api.unwrap());
    let (reply, ()) = tokio::join!(api.call(input(), None), async {
        let bytes = station.receive_bytes().await.unwrap();
        assert!(
            !serde_json::from_slice::<Call>(&bytes)
                .unwrap()
                .status_upgrade
        );
        station.send(&Delivery::Status).await.unwrap();
    });
    assert!(matches!(reply,Err(e) if e.kind()==io::ErrorKind::InvalidData));
}

#[test]
fn only_plain_reads_offer_presentation() {
    let mut edit = input();
    edit.projection = true;
    assert!(transfer(edit).is_err());
    let mut read = input();
    read.method = Method::GET;
    read.target = "/api/v1/status/stream/".parse().unwrap();
    read.body = RequestBody(Zeroizing::new(Vec::new()));
    read.status_upgrade = true;
    read.projection = true;
    assert!(transfer(read).is_err());
    let mut read = input();
    read.method = Method::GET;
    read.body = RequestBody(Zeroizing::new(Vec::new()));
    read.projection = true;
    assert!(transfer(read).unwrap().projection);
}

fn public_document() -> PublicRead {
    PublicRead {
        inventory: serde_json::json!({"mount":"/api/v1"}),
        revision: "r".into(),
        body: ReadBody::OpenApi,
    }
}

#[tokio::test]
async fn an_unselected_renderer_cannot_receive_a_document_in_place_of_a_write_or_stream() {
    for stream in [true, false] {
        let uid = rptadv_station_ipc::service_uid();
        let (one, two) = UnixStream::pair().unwrap();
        let (api, station) = tokio::join!(Link::connect(one, uid, None), Link::negotiate(two, uid));
        let mut api = Peer(api.unwrap());
        let mut station = station.unwrap();
        let mut request = input();
        if stream {
            request.method = Method::GET;
            request.target = "/api/v1/status/stream/".parse().unwrap();
            request.body = RequestBody(Zeroizing::new(Vec::new()));
            request.status_upgrade = true;
        }
        let (reply, ()) = tokio::join!(
            api.call(request, Some(|_, _| panic!("not a read"))),
            async {
                let bytes = station.receive_bytes().await.unwrap();
                assert!(!serde_json::from_slice::<Call>(&bytes).unwrap().projection);
                station
                    .send(&Delivery::Read(public_document()))
                    .await
                    .unwrap();
            }
        );
        assert!(matches!(reply,Err(e) if e.kind()==io::ErrorKind::InvalidData));
    }
}

#[tokio::test]
async fn renderer_preserves_declared_errors_and_caps_response_size() {
    let request = || "/api/v1/openapi.json".parse().unwrap();
    let response = render(
        |_, _| Err(StatusCode::SERVICE_UNAVAILABLE),
        request(),
        public_document(),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.body().is_empty());
    let failure = render(
        |_, _| Ok(Response::new(vec![0; RESPONSE_BYTES + 1])),
        request(),
        public_document(),
    )
    .await;
    assert!(matches!(failure,Err(e) if e.kind()==io::ErrorKind::InvalidData));
}
