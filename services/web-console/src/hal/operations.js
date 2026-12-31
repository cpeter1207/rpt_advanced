import { actionVariants, schemaNode } from '../configuration/authoring.js';
import { HalError, waitForRetry } from './client.js';

const transientStatuses = new Set([408, 425, 429, 500, 502, 503, 504]);

export async function retryPortOperation(request, signal) {
  for (let attempt = 0; ; attempt++) {
    signal.throwIfAborted();
    try {
      return await request();
    } catch (error) {
      const transient = error instanceof TypeError || error instanceof HalError &&
        (transientStatuses.has(error.status) || error.code === 'invalid_response');
      if (!transient || attempt === 10) throw error;
      await waitForRetry(Math.min(250 * 2 ** attempt, 4000), signal);
    }
  }
}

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
  // The boot-scoped URI and create precondition make an exact replay safe even
  // if the first PUT dispatched the operation and its response was lost.
  const options = { create: true, body: { configuration: { ...configuration, submitted: true } }, signal };
  let result = await retryPortOperation(() => api.write(entry, target, 'PUT', options), signal);
  onReceipt(result.body.receipt);
  for (let attempt = 0; attempt < 12 && result.body.receipt?.state === 'submitted'; attempt++) {
    await waitForRetry(500, signal);
    result = await retryPortOperation(async () =>
      await api.follow(result, 'self', { signal }) ?? await api.get(target, { signal }), signal);
    onReceipt(result.body.receipt);
  }
}
