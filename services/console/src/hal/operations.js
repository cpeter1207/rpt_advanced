import { actionVariants, schemaNode } from '../configuration/authoring.js';

export async function discoverOperationRequest(api, entry, signal) {
  const operations = await api.follow(entry, 'rpt:operations', { signal });
  const previewId = '00000000-0000-4000-8000-000000000000';
  const [target] = api.links(operations, 'rpt:request', { request: previewId });
  if (!target || !(await api.methods(entry, target)).has('PUT')) return;
  const schema = await api.requestSchema(entry, target, 'PUT', { signal });
  const action = schemaNode(schema, schema?.properties?.configuration)?.properties?.action;
  return { operations, schema, actions: actionVariants(schema, action) };
}

export function operationOwner(status) {
  const active = status?.body.status;
  if (active?.active_revision && active.owner_generation != null) return active;
}

export function sameOperationOwner(first, second) {
  return Boolean(first && second && first.active_revision === second.active_revision &&
    first.owner_generation === second.owner_generation);
}

export const operationNeedsAttention = state => state === 'rejected' || state === 'indeterminate';

export async function submitPortOperation(api, entry, operations, configuration, signal, onReceipt) {
  const request = globalThis.crypto.randomUUID();
  const [target] = api.links(operations, 'rpt:request', { request });
  let result = await api.write(entry, target, 'PUT', {
    create: true, body: { configuration: { ...configuration, submitted: true } }, signal,
  });
  onReceipt(result.body.receipt);
  for (let attempt = 0; attempt < 12 && result.body.receipt?.state === 'submitted'; attempt++) {
    await new Promise(resolve => setTimeout(resolve, 500));
    signal.throwIfAborted();
    result = await api.follow(result, 'self', { signal }) ?? await api.get(target, { signal });
    onReceipt(result.body.receipt);
  }
}
