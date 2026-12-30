import assert from 'node:assert/strict';
import test from 'node:test';
import { createHalClient, HalError } from '../src/hal/client.js';
import { submitPortOperation } from '../src/hal/operations.js';

const origin = 'https://console.test';
const reply = (body, init) => Response.json(body, init);

test('discovery resolves relative HAL links and drops cross-origin extensions', async () => {
  const fetched = [];
  const api = createHalClient({ origin, fetcher: async (url) => {
    fetched.push(url);
    return reply({ _links: { item: [{ href: 'members/a/' }, { href: 'https://elsewhere.test/' }],
      request: { href: 'requests/{request}/', templated: true } } }, { headers: { ETag: '"v1"' } });
  } });
  const entry = await api.get('/api/');
  assert.equal(entry.etag, '"v1"');
  assert.deepEqual(api.links(entry, 'item'), [`${origin}/api/members/a/`]);
  assert.equal(await api.follow(entry, 'missing'), undefined);
  await api.follow(entry, 'request', { variables: { request: 'a/b' } });
  assert.deepEqual(fetched, [`${origin}/api/`, `${origin}/api/requests/a%2Fb/`]);
  await assert.rejects(api.get('https://elsewhere.test/'), HalError);
});

test('OpenAPI discovery keeps the local route when another server is advertised first', async () => {
  const requests = [];
  const entry = { url: origin + '/api/', body: { _links: { describedby: { href: 'openapi.json' } } } };
  const target = '/api/ports/station/';
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    requests.push([url, init.method]);
    if (init.method === 'GET') {
      assert.equal(url, origin + '/api/openapi.json');
      return reply({
        servers: [{ url: 'https://other.test/api' }, { url: 'http://[' }, { url: './' }],
        paths: { '/ports/{port}/': { patch: {
          parameters: [{ in: 'header', name: 'If-Match', required: true }],
          requestBody: { content: { 'application/json-patch+json': {} } },
        } } },
      });
    }
    assert.equal(url, origin + target);
    assert.equal(init.headers.get('If-Match'), '"current"');
    return new Response(null, { status: 204 });
  } });
  assert.deepEqual(await api.methods(entry, target), new Set(['PATCH']));
  const saved = await api.write(entry, target, 'PATCH', { etag: '"current"', body: [] });
  assert.equal(saved.status, 204);
  await assert.rejects(api.write(entry, 'https://other.test' + target, 'PATCH', { etag: '"current"', body: [] }),
    { code: 'link_unavailable' });
  assert.deepEqual(requests, [[origin + '/api/openapi.json', 'GET'], [origin + target, 'PATCH']]);
});

test('writes enforce the current advertised method, media and precondition', async () => {
  const updates = [];
  let allowPatch = true;
  const api = createHalClient({ origin, csrfToken: 'fixture', fetcher: async (url, init) => {
    if (url.endsWith('/api/')) return reply({ _links: { describedby: { href: 'openapi.json' } } });
    if (url.endsWith('openapi.json')) return reply({ servers: [{ url: '/api' }], paths: {
      '/ports/{port}/': { get: {}, ...(allowPatch ? { patch: { parameters: [
        { in: 'header', name: 'If-Match', required: true },
      ], requestBody: { content: { 'application/json-patch+json': {} } } } } : {}) },
    } });
    updates.push(init);
    return reply({}, { status: 405 });
  } });
  const entry = await api.get('/api/');
  const target = '/api/ports/a/';
  const body = [{ op: 'replace', path: '/configuration/enabled', value: false }];
  await assert.rejects(api.write(entry, target, 'PATCH', { body }), { code: 'precondition_required' });
  await assert.rejects(api.write(entry, target, 'PATCH', { body, etag: '"v1"' }), { status: 405 });
  assert.equal(updates[0].headers.get('If-Match'), '"v1"');
  assert.equal(updates[0].headers.get('X-CSRF-Token'), 'fixture');
  assert.equal(updates[0].headers.get('Content-Type'), 'application/json-patch+json');
  assert.equal(updates[0].credentials, 'same-origin');
  assert.equal(updates[0].redirect, 'manual');
  assert.deepEqual(JSON.parse(updates[0].body), body);
  allowPatch = false;
  await assert.rejects(api.write(entry, target, 'PATCH', { body, etag: '"v1"' }), { code: 'method_unavailable' });
  assert.equal(updates.length, 1);
});

test('request schema discovery retries the same HAL entry after an exhausted OpenAPI read', async () => {
  const entry = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const schema = { type: 'object', required: ['configuration'] };
  let attempts = 0;
  const api = createHalClient({ origin, fetcher: async (url) => {
    assert.equal(url, origin + '/api/openapi.json');
    if (++attempts <= 3) return reply({ error: 'unavailable' }, { status: 503 });
    return reply({ servers: [{ url: '/api' }], paths: {
      '/ports/': { post: { requestBody: { content: { 'application/hal+json': { schema } } } } },
    } });
  } });
  await assert.rejects(api.requestSchema(entry, '/api/ports/', 'POST'), { status: 503 });
  assert.deepEqual(await api.requestSchema(entry, '/api/ports/', 'POST'), schema);
  assert.equal(attempts, 4);
});

test('a write body needs an advertised media type before any mutation is sent', async () => {
  const entry = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const requests = [];
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    requests.push([url, init.method]);
    if (url === origin + '/api/openapi.json') {
      return reply({ servers: [{ url: '/api' }], paths: {
        '/ports/{port}/': { patch: {
          parameters: [{ in: 'header', name: 'If-Match', required: true }],
          requestBody: { required: true, content: {} },
        } },
      } });
    }
    return reply({}, { status: 202 });
  } });
  const body = [{ op: 'replace', path: '/configuration/enabled', value: false }];
  await assert.rejects(api.write(entry, '/api/ports/fixture/', 'PATCH', { etag: '"v1"', body }),
    { code: 'media_unavailable' });
  assert.deepEqual(requests, [[origin + '/api/openapi.json', 'GET']]);
});

test('login responses retire the current authorization without following redirects', async () => {
  for (const status of [401, 302]) {
    let expired = 0;
    const api = createHalClient({ origin, onUnauthorized: () => expired++,
      fetcher: async () => new Response('', { status }) });
    await assert.rejects(api.get('/api/'), { code: 'unauthorized' });
    assert.equal(expired, 1);
  }
});

test('HAL creation follows the advertised schema and deletes an empty response with its validator', async () => {
  const writes = [];
  const description = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const schema = { type: 'object', properties: { name: { type: 'string' } } };
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    switch (new URL(url).pathname) {
      case '/api/openapi.json':
        return reply({ servers: [{ url: './' }], paths: {
          '/ports/': { post: {
            parameters: [{ in: 'header', name: 'If-None-Match', required: true }],
            requestBody: { content: { 'application/hal+json': { schema: { $ref: 'schema/port' } } } },
          } },
          '/ports/{port}/': { delete: { parameters: [{ in: 'header', name: 'If-Match', required: true }] } },
        } });
      case '/api/schema/port': return reply(schema);
      default:
        writes.push([url, init]);
        return init.method === 'POST' ? reply({}, { status: 201, headers: { Location: 'fixture/' } })
          : new Response(null, { status: 204 });
    }
  } });
  const collection = '/api/ports/';
  const member = '/api/ports/fixture/';
  assert.deepEqual(await api.requestSchema(description, collection, 'POST'), schema);
  assert.equal(await api.requestSchema(description, member, 'DELETE'), undefined);
  const created = await api.write(description, collection, 'POST', { create: true, body: { name: 'Two meters' } });
  assert.equal(created.location, origin + member);
  assert.equal(writes[0][1].headers.get('If-None-Match'), '*');
  await assert.rejects(api.write(description, member, 'DELETE', { create: true }), { code: 'precondition_required' });
  await assert.rejects(api.write(description, member, 'DELETE', { etag: 'W/"one"' }), { code: 'precondition_required' });
  const removed = await api.write(description, member, 'DELETE', { etag: '"one"' });
  assert.equal(removed.body, undefined);
  assert.equal(removed.status, 204);
  assert.equal(writes[1][1].headers.get('If-Match'), '"one"');
  assert.equal(writes[1][1].headers.get('Content-Type'), null);
  assert.equal(writes.length, 2);
});

test('HAL query templates omit unavailable values and refuse incomplete resource links', () => {
  const api = createHalClient({ origin });
  const value = '/api/snapshot/{?site,port}';
  assert.equal(api.resolve(value, { variables: { site: true, port: 'a/b' } }),
    origin + '/api/snapshot/?site=true&port=a%2Fb');
  assert.equal(api.resolve(value, { variables: { port: null } }), origin + '/api/snapshot/');
  for (const invalid of ['/api/ports/{port}/', '/api/{unsupported!}', '/api/#private', 'http://[']) {
    assert.throws(() => api.resolve(invalid), { code: 'link_unavailable' });
  }
});

test('HAL path templates surface an unencodable identifier before opening a request', () => {
  const api = createHalClient({ origin });
  const resource = { url: origin + '/api/ports/', body: { _links: {
    'rpt:port': { href: '{id}/', templated: true },
  } } };
  assert.throws(() => api.links(resource, 'rpt:port', { id: '\uD800' }), URIError);
});

test('HAL reports sanitized failures and rejects non-JSON successful resource responses', async () => {
  for (const [response, error] of [
    [reply({ error: 'stale_revision' }, { status: 412 }), { code: 'stale_revision', status: 412 }],
    [reply({ error: 'private operator data' }, { status: 400 }), { code: 'request_failed', status: 400 }],
    [reply({ error: { toString: null } }, { status: 400 }), { code: 'request_failed', status: 400 }],
    [new Response('<html>configuration</html>'), { code: 'invalid_response', status: 200 }],
  ]) {
    const api = createHalClient({ origin, fetcher: async () => response });
    await assert.rejects(api.get('/api/configuration/'), error);
  }
});

test('a canceled HAL write never sends a mutation while discovery is still finishing', async () => {
  const controller = new AbortController();
  let writes = 0;
  const description = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const api = createHalClient({ origin, fetcher: async (url) => {
    if (url.endsWith('openapi.json')) {
      controller.abort();
      return reply({ paths: { '/api/ports/': { post: {} } } });
    }
    writes++;
    return reply({});
  } });
  await assert.rejects(api.write(description, '/api/ports/', 'POST', { signal: controller.signal }), { name: 'AbortError' });
  assert.equal(writes, 0);
});

test('unavailable HAL discovery does not advertise or send a resource mutation', async () => {
  const sent = [];
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    sent.push([url, init.method]);
    return reply({});
  } });
  const entry = { body: { _links: { self: { href: '/api/' } } }, url: origin + '/api/' };
  const member = '/api/configuration/ports/two-meters/';
  assert.deepEqual(await api.methods(undefined, member), new Set());
  assert.deepEqual(await api.methods(entry, member), new Set());
  await assert.rejects(api.write(entry, member, 'DELETE'), { code: 'method_unavailable' });
  assert.deepEqual(sent, []);
});

test('HAL defaults to the current browser origin', (t) => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, 'location');
  Object.defineProperty(globalThis, 'location', { configurable: true, value: new URL(origin + '/console/') });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, 'location', previous);
    else delete globalThis.location;
  });
  const api = createHalClient();
  assert.equal(api.resolve('/api/'), origin + '/api/');
});

test('OpenAPI can advertise no paths or operations with no request body', async () => {
  const entry = { body: { _links: { describedby: { href: '/openapi.json' } } }, url: origin + '/api/' };
  const requested = [];
  let description = {};
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    requested.push([new URL(url).pathname, init.method]);
    return url.endsWith('openapi.json') ? reply(description) : new Response(null, { status: 204 });
  } });
  assert.deepEqual(await api.methods(entry, '/api/ports/'), new Set());
  description = { paths: { '/api/ports/current/': { delete: {} } } };
  const renewed = { ...entry };
  const target = '/api/ports/current/';
  assert.deepEqual(await api.methods(renewed, target), new Set(['DELETE']));
  await assert.rejects(api.write(renewed, target, 'DELETE', { body: {} }), { code: 'media_unavailable' });
  assert.equal((await api.write(renewed, target, 'DELETE')).status, 204);
  assert.deepEqual(requested, [['/openapi.json', 'GET'], ['/openapi.json', 'GET'], [target, 'DELETE']]);
});

test('polls a submitted operation on its original HAL member when the receipt link is off-origin', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const boot = '2452bb78-32d4-484a-937c-787a20c0671b';
  const config = {
    action: { action: 'link_status' },
    targets: ['be09725c-7817-4c84-9521-6a70bd882612'],
    expected_active_revision: 'revision-1',
  };
  const entry = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const operations = { body: { _links: { 'rpt:request': { href: boot + '/{request}/', templated: true } } },
    url: origin + '/api/operations/' };
  const submitted = Promise.withResolvers();
  const requests = [];
  const receipts = [];
  let member;
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    if (url === origin + '/api/openapi.json') {
      return reply({ servers: [{ url: '/api' }], paths: {
        '/operations/{boot}/{request}/': { get: {}, put: {
          parameters: [{ in: 'header', name: 'If-None-Match', required: false }],
          requestBody: { content: { 'application/hal+json': {} } },
        } },
      } });
    }
    requests.push([init.method, url]);
    if (init.method === 'PUT') {
      assert.equal(new URL(url).origin, origin);
      assert.ok(new URL(url).pathname.startsWith('/api/operations/' + boot + '/'));
      member = url;
      assert.equal(init.headers.get('If-None-Match'), '*');
      assert.deepEqual(JSON.parse(init.body), { configuration: { ...config, submitted: true } });
      return reply({ receipt: { state: 'submitted' }, _links: {
        self: { href: 'https://elsewhere.test' + new URL(url).pathname },
      } }, { status: 201 });
    }
    assert.equal(url, member);
    return reply({ receipt: { state: 'completed' } });
  } });

  const task = submitPortOperation(api, entry, operations, config, new AbortController().signal, receipt => {
    receipts.push(receipt.state);
    if (receipt.state === 'submitted') submitted.resolve();
  });
  await Promise.race([submitted.promise, task]);
  t.mock.timers.tick(500);
  await task;
  assert.deepEqual(receipts, ['submitted', 'completed']);
  assert.deepEqual(requests, [['PUT', member], ['GET', member]]);
});


test('a DTMF retry recovers a lost receipt by replaying the exact operation', async () => {
  const writes = [];
  const receipts = [];
  const config = {
    action: { action: 'execute_dtmf', digits: '*70#' },
    targets: ['fixture-port'],
    expected_active_revision: 'revision-1',
  };
  let dispatches = 0;
  const api = {
    links: (_, rel, { request }) => {
      assert.equal(rel, 'rpt:request');
      return ['/operations/fixture-boot/' + request + '/'];
    },
    async write(_entry, target, method, { create, body }) {
      writes.push({ target, method, create, body });
      if (writes.length === 1) throw new HalError('unavailable', 503);
      if (writes.length === 2) {
        dispatches++;
        throw new TypeError('Lost response after acceptance');
      }
      assert.deepEqual(writes[2], writes[1]);
      return { body: { receipt: { state: 'completed' } } };
    },
  };
  await submitPortOperation(api, {}, {}, config, new AbortController().signal,
    receipt => receipts.push(receipt.state));
  assert.equal(writes.length, 3);
  assert.deepEqual(writes[0], writes[1]);
  assert.equal(writes[0].method, 'PUT');
  assert.equal(writes[0].create, true);
  assert.deepEqual(writes[0].body.configuration, { ...config, submitted: true });
  assert.equal(dispatches, 1);
  assert.deepEqual(receipts, ['completed']);
});

test('a transient receipt refresh never resubmits an accepted operation', async () => {
  let writes = 0;
  let reads = 0;
  const receipts = [];
  const api = {
    links: () => ['/operations/fixture/1/'],
    async write() {
      writes++;
      return { body: { receipt: { state: 'submitted' } } };
    },
    async follow() {
      if (++reads === 1) throw new HalError('request_failed', 502);
      return { body: { receipt: { state: 'completed' } } };
    },
  };
  await submitPortOperation(api, {}, {}, {}, new AbortController().signal,
    receipt => receipts.push(receipt.state));
  assert.equal(writes, 1);
  assert.equal(reads, 2);
  assert.deepEqual(receipts, ['submitted', 'completed']);
});

test('a permanent rejection or an abort during backoff never retries the operation', async () => {
  for (const aborted of [false, true]) {
    let writes = 0;
    const controller = new AbortController();
    const api = {
      links: () => ['/operations/fixture/1/'],
      async write() {
        writes++;
        if (!aborted) throw new HalError('forbidden', 403);
        setTimeout(() => controller.abort(), 0);
        throw new HalError('unavailable', 503);
      },
    };
    await assert.rejects(submitPortOperation(api, {}, {}, {}, controller.signal, () => {}),
      aborted ? { name: 'AbortError' } : { code: 'forbidden', status: 403 });
    assert.equal(writes, 1);
  }
});


test('HAL GET retries a saturated controller queue and a lost connection', async () => {
  const attempts = [];
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    attempts.push([url, init.method]);
    if (attempts.length === 1) return new Response(null, { status: 503 });
    if (attempts.length === 2) throw new TypeError('Failed to fetch');
    return reply({ configuration: { enabled: true } }, { headers: { ETag: '"current"' } });
  } });
  const target = '/api/configuration/';
  const recovered = await api.get(target);
  assert.equal(recovered.body.configuration.enabled, true);
  assert.equal(recovered.etag, '"current"');
  assert.deepEqual(attempts, Array(3).fill([origin + target, 'GET']));
});

test('HAL GET stops after its transient retry budget and surfaces the last failure', async () => {
  const statuses = [502, 503, 504];
  const attempts = [];
  const api = createHalClient({ origin, fetcher: async () => {
    const status = statuses[attempts.length] ?? 500;
    attempts.push(status);
    return reply({ error: 'unavailable' }, { status });
  } });
  await assert.rejects(api.get('/api/configuration/'), { code: 'unavailable', status: 504 });
  assert.deepEqual(attempts, statuses);
});

test('HAL GET aborts when navigation leaves during a retry wait', async () => {
  const controller = new AbortController();
  let attempts = 0;
  const api = createHalClient({ origin, fetcher: async () => {
    ++attempts;
    setTimeout(() => controller.abort(), 0);
    return new Response(null, { status: 503 });
  } });
  const options = { signal: controller.signal };
  await assert.rejects(api.get('/api/configuration/', options), { name: 'AbortError' });
  assert.equal(attempts, 1);
  await assert.rejects(api.get('/api/configuration/', options), { name: 'AbortError' });
  assert.equal(attempts, 1);
});

test('HAL writes and permanent GET failures are never retried', async () => {
  const requests = [];
  const entry = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const api = createHalClient({ origin, fetcher: async (url, init) => {
    requests.push([url, init.method]);
    if (url.endsWith('/openapi.json')) {
      return reply({ servers: [{ url: '/api' }], paths: { '/configuration/': { patch: {} } } });
    }
    return new Response(null, { status: init.method === 'GET' ? 404 : 503 });
  } });
  const path = '/api/configuration/';
  await assert.rejects(api.get(path), { status: 404 });
  await assert.rejects(api.write(entry, path, 'PATCH'), { status: 503 });
  assert.deepEqual(requests, [[origin + path, 'GET'], [origin + '/api/openapi.json', 'GET'], [origin + path, 'PATCH']]);
});
