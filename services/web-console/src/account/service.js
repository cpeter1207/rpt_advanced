/** Public fields for the access roster. Credentials are only present on issue receipts. */
export function accessMembers(api, collection, field) {
  const items = collection.body._embedded?.items;
  if (!Array.isArray(items)) return [];
  return items.flatMap(item => {
    if (typeof item?.[field] !== 'string') return [];
    const [target] = api.links({ body: item, url: collection.url }, 'self');
    return target ? [{ name: item[field], target, ...(item.managed ? { managed: true } : {}) }] : [];
  });
}

// Older controllers did not advertise actor-specific capabilities.
export function accessCapability(entry, capability) {
  const permissions = entry?.body?.permissions;
  return permissions === undefined || permissions?.[capability] === true;
}

export const maskedPin = '••••••••';

export function accessChanges(draft, { password, pin }) {
  const changes = { ...draft };
  if (password) changes.password = password;
  if (changes.mailbox && pin && pin !== maskedPin) changes.mailbox = { ...changes.mailbox, pin };
  return changes;
}
