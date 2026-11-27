import { useEffect, useState } from 'react';

/** Resolve registration kinds from the current port's advertised account collections. */
export async function registrationLabels(api, port, linkIds, phoneIds, signal) {
  return new Map((await Promise.all([
    ['allstarlink', linkIds], ['echolink', linkIds], ['phone-patch', phoneIds.length > 1 ? phoneIds : []],
  ].map(async ([service, wanted]) => {
    if (!wanted.length) return [];
    try {
      const accounts = await api.follow(port, 'rpt:' + service, { signal });
      const available = accounts?.body.configuration?.members;
      const members = Array.isArray(available) ? wanted.filter(id => available.includes(id)) : [];
      // A single registration needs only its service name. Read public names
      // when several members of the same service need to be distinguished.
      const names = new Map(members.length > 1 ? (await Promise.all(api.links(accounts, 'item').map(async url => {
        try {
          const { body } = await api.get(url, { signal });
          const { name, callsign, node_number } = body.configuration ?? {};
          return [body.id, name || callsign || node_number];
        } catch {
          return [];
        }
      }))).filter(([id]) => id) : []);
      return members.map((id) => [id, { service, name: names.get(id) }]);
    } catch {
      return [];
    }
  }))).flat());
}

/** Keep lookup requests independent of sample updates and fence results by scope and membership. */
export function useRegistrationLabels(api, port, links, phones, revision) {
  const linkIds = JSON.stringify(Object.keys(links).sort());
  const phoneIds = JSON.stringify(Object.keys(phones).sort());
  const [loaded, setLoaded] = useState();
  useEffect(() => {
    const links = JSON.parse(linkIds);
    const phones = JSON.parse(phoneIds);
    if (!api || !port || (!links.length && phones.length < 2)) return;
    const controller = new AbortController();
    const { signal } = controller;
    registrationLabels(api, port, links, phones, signal).then(labels => {
      if (!signal.aborted) setLoaded({ port, revision, linkIds, phoneIds, labels });
    });
    return () => controller.abort();
  }, [api, port, revision, linkIds, phoneIds]);
  return loaded && loaded.port === port && loaded.revision === revision
    && loaded.linkIds === linkIds && loaded.phoneIds === phoneIds ? loaded.labels : undefined;
}
