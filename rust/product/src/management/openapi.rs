//! The installed provider describes routes. Profile reads still require the live station.
pub(super) use rptadv_controller_routes::schema::{ManagementError, media};
#[cfg(test)]
mod tests {
    use super::super::{Api, Observed};
    #[test]
    fn webrtc_profile_links_to_runtime_schemas() {
        let api = Api::with_webrtc("/api/v1", true).unwrap();
        let live = Observed::default();
        let profile = "/profiles/webrtc-sessions/";
        let (route, params) = api
            .lookup(&format!("{}{profile}", api.mount))
            .map(|(r, _)| (r, r.match_path(profile).unwrap()))
            .unwrap();
        let profile = api.read(route, params, profile, None, &live, None).unwrap();
        assert_eq!(
            profile["_links"]["describedby"]["href"],
            "/api/v1/schemas/webrtc-sessions-response/"
        );
        assert_eq!(
            profile["_links"]["rpt:request"]["href"],
            "/api/v1/schemas/webrtc-sessions-create/"
        );
    }
}
