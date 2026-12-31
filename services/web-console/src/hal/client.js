/** A value-free API failure suitable for localized feedback. */
export class HalError extends Error {
  constructor(code, status = 0) {
    super(code);
    this.code = code;
    this.status = status;
  }
}

const methodNames = ['GET', 'PUT', 'PATCH', 'POST', 'DELETE'];
export const strongValidator = /^"[^"\x00-\x20\x7f]+"$/;

const readAttempts = 3;

export function waitForRetry(delay, signal) {
  signal?.throwIfAborted();
  return new Promise((resolve, reject) => {
    const abort = () => {
      clearTimeout(timer);
      reject(signal.reason);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', abort);
      resolve();
    }, delay);
    signal?.addEventListener('abort', abort, { once: true });
  });
}

/** HAL navigation and conditional writes through the browser's authenticated ingress. */
export function createHalClient({
  origin = globalThis.location?.origin, fetcher = globalThis.fetch, onUnauthorized, csrfToken,
} = {}) {
  const root = new URL(origin);
  const descriptions = new WeakMap();

  function resolve(target, { base = root.href, variables = {} } = {}) {
    const href = typeof target === 'string' ? target : target?.href ?? target?.url;
    if (typeof href !== 'string' || href === '') throw new HalError('link_unavailable');
    const expanded = href.replace(/\{([?&]?)([\w,-]+)\}/g, (_, operator, names) => {
      const keys = names.split(',');
      if (operator) {
        const query = new URLSearchParams();
        for (const key of keys) {
          if (Object.hasOwn(variables, key) && variables[key] != null) query.set(key, variables[key]);
        }
        return query.size ? `${operator}${query}` : '';
      }
      return keys.map(key => {
        if (!Object.hasOwn(variables, key) || variables[key] == null) throw new HalError('link_unavailable');
        return encodeURIComponent(variables[key]);
      }).join(',');
    });
    if (/[{}]/.test(expanded)) throw new HalError('link_unavailable');
    let url;
    try {
      url = new URL(expanded, base);
    } catch {
      throw new HalError('link_unavailable');
    }
    if (url.origin !== root.origin || !/^https?:$/.test(url.protocol) || url.username || url.password || url.hash) {
      throw new HalError('link_unavailable');
    }
    return url.href;
  }

  function resolveAdvertised(target, options) {
    try {
      return resolve(target, options);
    } catch (error) {
      if (!(error instanceof HalError)) throw error;
      return undefined;
    }
  }

  function links(resource, rel, variables) {
    const advertised = resource?.body?._links?.[rel];
    return (Array.isArray(advertised) ? advertised : [advertised])
      .map(link => resolveAdvertised(link, { base: resource?.url, variables })).filter(Boolean);
  }

  async function fetchRead(url, init) {
    const { signal } = init;
    for (let attempt = 1; ; attempt++) {
      signal?.throwIfAborted();
      let reply;
      try {
        reply = await fetcher(url, init);
      } catch (error) {
        if (attempt === readAttempts || !(error instanceof TypeError)) throw error;
      }
      if (reply && (attempt === readAttempts || ![502, 503, 504].includes(reply.status))) return reply;
      void reply?.body?.cancel().catch(() => {});
      // Stagger concurrent reads so they do not all rejoin the queue together.
      await waitForRetry(attempt * 75 + Math.random() * 100, signal);
    }
  }

  async function request(url, { method = 'GET', signal, body, headers = new Headers() } = {}) {
    headers.set('Accept', 'application/hal+json, application/schema+json, application/json');
    const init = { method, headers, body, signal, cache: 'no-store',
      credentials: 'same-origin', redirect: 'manual', mode: 'same-origin' };
    const reply = method === 'GET' ? await fetchRead(url, init) : await fetcher(url, init);
    signal?.throwIfAborted();
    if (reply.type === 'opaqueredirect' || (reply.status >= 300 && reply.status < 400) || reply.status === 401) {
      onUnauthorized?.();
      throw new HalError('unauthorized', reply.status);
    }
    const data = reply.status === 204 ? undefined : await reply.json().catch(() => undefined);
    signal?.throwIfAborted();
    if (!reply.ok) {
      const failure = data?.error;
      const code = typeof failure === 'string' && /^[a-z][a-z0-9_-]{0,63}$/.test(failure)
        ? failure : 'request_failed';
      throw new HalError(code, reply.status);
    }
    if (reply.status !== 204 && (data === null || typeof data !== 'object')) {
      throw new HalError('invalid_response', reply.status);
    }
    const location = reply.headers.get('Location');
    return { body: data, url, etag: reply.headers.get('ETag'), status: reply.status,
      location: location ? resolveAdvertised(location, { base: url }) : undefined };
  }

  async function get(target, options) {
    return request(resolve(target, options), options && { signal: options.signal });
  }

  async function follow(resource, rel, options) {
    const [url] = links(resource, rel, options?.variables);
    return url && get(url, options);
  }

  // The route inventory is fixed within an entry read. A 405 retires the cached description.
  function describe(entry) {
    if (!entry) return Promise.resolve(undefined);
    if (!descriptions.has(entry)) {
      descriptions.set(entry, follow(entry, 'describedby').catch(error => {
        descriptions.delete(entry);
        throw error;
      }));
    }
    return descriptions.get(entry);
  }

  async function pathItem(entry, url) {
    const doc = await describe(entry);
    if (!doc) return undefined;
    const { pathname } = new URL(url);
    for (const [path, item] of Object.entries(doc.body.paths ?? {})) {
      for (const server of item.servers ?? doc.body.servers ?? [{ url: '/' }]) {
        const base = resolveAdvertised(server?.url, { base: doc.url });
        if (!base) continue;
        const serverPath = new URL(base).pathname.replace(/\/$/, '');
        const template = (serverPath + path).split('/');
        const segments = pathname.split('/');
        if (template.length === segments.length && template.every((part, i) =>
          /^\{[^{}]+\}$/.test(part) ? segments[i] !== '' : part === segments[i])) return item;
      }
    }
  }

  async function methods(entry, target, options) {
    const item = await pathItem(entry, resolve(target, options));
    return new Set(methodNames.filter(method => item?.[method.toLowerCase()]));
  }

  async function requestSchema(entry, target, method, options) {
    const url = resolve(target, options);
    const operation = (await pathItem(entry, url))?.[method.toLowerCase()];
    const [, content] = Object.entries(operation?.requestBody?.content ?? {})[0] ?? [];
    const schema = content?.schema;
    if (!schema) return undefined;
    if (!schema.$ref) return schema;
    return (await get(schema.$ref, { base: (await describe(entry)).url, signal: options?.signal })).body;
  }

  async function write(entry, target, method, options = {}) {
    const url = resolve(target, options);
    const { body, signal, etag, create } = options;
    const item = await pathItem(entry, url);
    signal?.throwIfAborted();
    const operation = item?.[method.toLowerCase()];
    if (method === 'GET' || !methodNames.includes(method) || !operation) throw new HalError('method_unavailable');
    const parameters = [...(item.parameters ?? []), ...(operation.parameters ?? [])];
    const header = name => parameters.find(p => p.in === 'header' && p.name.toLowerCase() === name);
    const current = header('if-match');
    const headers = new Headers();
    if (create) {
      if (!header('if-none-match') || current?.required) throw new HalError('precondition_required');
      headers.set('If-None-Match', '*');
    } else if (current || etag) {
      if (!strongValidator.test(etag ?? '')) throw new HalError('precondition_required');
      headers.set('If-Match', etag);
    }
    if (body !== undefined) {
      const [media] = Object.keys(operation.requestBody?.content ?? {});
      if (!media) throw new HalError('media_unavailable');
      headers.set('Content-Type', media);
    }
    const token = typeof csrfToken === 'function' ? csrfToken() : csrfToken;
    if (token) headers.set('X-CSRF-Token', token);
    try {
      return await request(url, { method, signal, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    } catch (error) {
      if (error.status === 405) descriptions.delete(entry);
      throw error;
    }
  }

  return { resolve, links, get, follow, methods, requestSchema, write };
}
