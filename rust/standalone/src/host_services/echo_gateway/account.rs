//! Only the Product participant may change the selected account inventory.
//! Copy borrowed ABI settings before returning. The station retains protected
//! credential bytes until the last corresponding selection has retired.
use super::{Binding, Direct, Uuid};
use crate::host_services::{abi, echo};
use rptadv_echo_ipc::{CredentialSpans, ProxySettings};
use rptadv_peer_support::sealed_records::SecretBytes;
use std::sync::Arc;

pub(super) struct Account {
    pub key: Binding,
    pub settings: Direct,
    pub jitter: [u32; 3],
    pub secret: SecretBytes,
    pub proxy_secret: Option<SecretBytes>,
}

impl Account {
    pub(super) fn credentials(&self) -> CredentialSpans<'_> {
        CredentialSpans {
            directory: Some(self.secret.expose_bytes()),
            proxy: self.proxy_secret.as_ref().map(SecretBytes::expose_bytes),
        }
    }
}

// Product retains every synchronous borrowed record and nested span for this call.
unsafe fn checked_row<'a>(
    input: *const abi::rptadv_managed_echo_row_v1,
) -> Option<(&'a abi::rptadv_managed_echo_row_v1, &'a echo::AccountConfig)> {
    if input.is_null() || !input.is_aligned() {
        return None;
    }
    let [size, version] = unsafe { input.cast::<[u32; 2]>().read() };
    if version != 1 || (size as usize) < size_of::<abi::rptadv_managed_echo_row_v1>() {
        return None;
    }
    let i = unsafe { &*input };
    if i.station_uuid == [0; 16]
        || i.account_uuid == [0; 16]
        || i.credential_version == [0; 16]
        || i.local_label == 0
        || i.directory_password.length == 0
        || i.directory_password.length > 4096
        || i.directory_password.data.is_null()
        || !(1..=4).contains(&i.role)
    {
        return None;
    }
    let p = i.settings.cast::<echo::AccountConfig>();
    if p.is_null() || !p.is_aligned() {
        return None;
    }
    let [sz, v] = unsafe { p.cast::<[u32; 2]>().read() };
    if (sz as usize) < size_of::<echo::AccountConfig>() || v != 1 {
        return None;
    }
    let config = unsafe { &*p };
    if config.local_node.length > 32
        || config.local_node.data.is_null()
        || unsafe { std::slice::from_raw_parts(config.local_node.data, config.local_node.length) }
            != i.local_label.to_string().as_bytes()
    {
        return None;
    }
    Some((i, config))
}
/// The caller lends the complete storage of the validated Product row for this call.
pub(super) unsafe fn capture(
    input: *const abi::rptadv_managed_echo_row_v1,
) -> Option<(u32, Arc<Account>)> {
    let (row, c) = unsafe { checked_row(input) }?;
    let mut budget = super::LIMIT as usize;
    let mut text = |span: echo::ByteSpan| {
        if span.length == 0 {
            return Some(String::new());
        }
        budget = budget.checked_sub(span.length)?;
        // SAFETY: each nonempty span is borrowed for the complete callback.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::NonNull::new(span.data.cast_mut())?.as_ptr(),
                span.length,
            )
        };
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    };
    let station = &c.station;
    let transport = &c.transport;
    let p = &c.policy;
    if c.enabled != 1 {
        return None;
    }
    let proxy_version = Uuid::from_bytes(row.proxy_credential_version);
    let (proxy, proxy_version, proxy_secret) = match transport.kind {
        0 if proxy_version.is_nil() && row.proxy_password.length == 0 => (None, None, None),
        1 if transport.proxy_port != 0
            && transport.proxy_host.length != 0
            && !proxy_version.is_nil()
            && (1..=4096).contains(&row.proxy_password.length)
            && !row.proxy_password.data.is_null() =>
        {
            let host = text(transport.proxy_host)?;
            // SAFETY: the checked nonempty span remains live through capture.
            let bytes = unsafe {
                std::slice::from_raw_parts(row.proxy_password.data, row.proxy_password.length)
            };
            (
                Some(ProxySettings {
                    host,
                    port: transport.proxy_port,
                }),
                Some(proxy_version),
                Some(SecretBytes::new(bytes.to_vec())),
            )
        }
        _ => return None,
    };
    let mut settings = Direct {
        proxy,
        aprs_server: text(c.aprs_server)?,
        callsign: text(c.callsign)?,
        node_number: c.node_number,
        name: text(station.name)?,
        location: text(station.location)?,
        email: text(station.email)?,
        status_message: text(station.status_message)?,
        latitude: station.latitude,
        longitude: station.longitude,
        frequency_mhz: station.frequency_mhz,
        tone_hz: station.tone_hz,
        power_w: station.power_w,
        antenna_height_m: station.antenna_height_m,
        antenna_gain_db: station.antenna_gain_db,
        antenna_direction_deg: station.antenna_direction_deg,
        bind_address: text(transport.bind_address)?.parse().ok()?,
        audio_port: transport.audio_port,
        max_stations: p.max_stations,
        max_pending_handshakes: p.max_pending_handshakes,
        heartbeat_interval_ms: p.heartbeat_interval_ms,
        heartbeat_timeout_ms: p.heartbeat_timeout_ms,
        receive_silence_timeout_ms: std::num::NonZeroU32::new(row.receive_silence_timeout_ms)?,
        connect_timeout_ms: p.connect_timeout_ms,
        directory_timeout_ms: p.directory_timeout_ms,
        registration_refresh_ms: p.registration_refresh_ms,
        directory_refresh_ms: p.directory_refresh_ms,
        directory_retry_ms: p.directory_retry_ms,
        directory_freshness_ms: p.directory_freshness_ms,
        receive_gain_db: p.receive_gain_db,
        transmit_gain_db: p.transmit_gain_db,
        announcement: p.announcement,
        telemetry: p.telemetry,
        telemetry_dynamic: p.telemetry_dynamic != 0,
        directory_servers: Vec::new(),
        allow: Vec::new(),
        deny: Vec::new(),
    };
    for (list, items) in [
        (transport.directory_servers, &mut settings.directory_servers),
        (p.allow, &mut settings.allow),
        (p.deny, &mut settings.deny),
    ] {
        if list.count == 0 {
            continue;
        }
        if list.count > super::LIMIT as usize / 3
            || list.items.is_null()
            || !list.items.is_aligned()
        {
            return None;
        }
        // SAFETY: bounded, initialized Product spans remain live through this call.
        for item in unsafe { std::slice::from_raw_parts(list.items, list.count) } {
            items.push(text(*item)?);
        }
    }
    // SAFETY: checked_row requires a nonempty readable span no larger than 4 KiB.
    let bytes = unsafe {
        std::slice::from_raw_parts(row.directory_password.data, row.directory_password.length)
    };
    Some((
        row.role,
        Arc::new(Account {
            key: Binding {
                port: Uuid::from_bytes(row.station_uuid),
                account: Uuid::from_bytes(row.account_uuid),
                version: Uuid::from_bytes(row.credential_version),
                label: row.local_label,
                proxy_credential_version: proxy_version,
            },
            settings,
            jitter: [row.minimum_ms, row.initial_ms, row.maximum_ms],
            secret: SecretBytes::new(bytes.to_vec()),
            proxy_secret,
        }),
    ))
}
