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
