const stationCollections = ['macros', 'events', 'messages', 'identifiers', 'announcements', 'tails', 'courtesies', 'alarms'];

export async function hasPortStationSettings(api, entry, signal) {
  const ports = await api.follow(entry, 'rpt:ports', { signal });
  if (!ports) throw new Error('Port collection unavailable');
  const collections = api.links(entry, 'rpt:access-roles').length ? stationCollections : [...stationCollections, 'mailboxes'];
  for (const href of api.links(ports, 'item')) {
    const port = await api.get(href, { signal });
    const metadata = port.body.configuration;
    if (metadata?.callsign !== undefined || metadata?.language !== undefined) return true;

    const read = relation => api.follow(port, 'rpt:' + relation, { signal });
    const [command, telemetry, signaling, ...members] = await Promise.all([
      read('command'), read('telemetry-settings'), read('tx-signaling'), ...collections.map(read),
    ]);
    const tx = signaling?.body.configuration;
    if (Object.keys(command?.body.configuration ?? {}).length || Object.keys(telemetry?.body.configuration ?? {}).length ||
        tx?.ptt?.timing?.hang_ms !== undefined || tx?.ctcss?.timing?.hang_ms !== undefined ||
        members.some(collection => api.links(collection, 'item').length > 0)) return true;
  }
  return false;
}
