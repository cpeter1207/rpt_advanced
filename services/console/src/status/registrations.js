import { useEffect, useState } from 'react';
import { entityName } from '../display-names.js';

const services = ['allstarlink', 'echolink', 'phone-patch'];

/** Resolve only configured registrations through the selected port's HAL account collections. */
async function configuredAccounts(api, port, signal) {
  return (await Promise.all(services.map(async service => {
    try {
      const accounts = await api.follow(port, 'rpt:' + service, { signal });
      const available = accounts?.body.configuration?.members;
      if (!Array.isArray(available)) return [];
      const names = new Map(available.length > 1
        ? (await Promise.all(api.links(accounts, 'item').map(async url => {
          try {
            const { body } = await api.get(url, { signal });
            return [body.id, entityName(body.configuration ?? {}, body.key)];
          } catch {
            return [];
          }
        }))).filter(([id]) => id) : []);
      return available.map(id => ({ id, service, name: names.get(id) }));
    } catch {
      return [];
    }
  }))).flat();
}

/** Refresh account metadata on demand and fence results by scope and revision. */
export function useRegistrationLabels(api, port, revision, refreshedAt) {
  const [loaded, setLoaded] = useState();
  useEffect(() => {
    if (!api || !port) return;
    const controller = new AbortController();
    const { signal } = controller;
    configuredAccounts(api, port, signal).then(accounts => {
      if (!signal.aborted) setLoaded({ port, revision, accounts });
    });
    return () => controller.abort();
  }, [api, port, revision, refreshedAt]);
  return loaded && loaded.port === port && loaded.revision === revision ? loaded.accounts : [];
}
