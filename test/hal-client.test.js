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

test('request schema discovery retries the same HAL entry after a temporary OpenAPI failure', async () => {
  const entry = { body: { _links: { describedby: { href: 'openapi.json' } } }, url: origin + '/api/' };
  const schema = { type: 'object', required: ['configuration'] };
  let attempts = 0;
  const api = createHalClient({ origin, fetcher: async (url) => {
    assert.equal(url, origin + '/api/openapi.json');
    if (++attempts === 1) return reply({ error: 'unavailable' }, { status: 503 });
    return reply({ servers: [{ url: '/api' }], paths: {
      '/ports/': { post: { requestBody: { content: { 'application/hal+json': { schema } } } } },
    } });
  } });
  await assert.rejects(api.requestSchema(entry, '/api/ports/', 'POST'), { status: 503 });
  assert.deepEqual(await api.requestSchema(entry, '/api/ports/', 'POST'), schema);
  assert.equal(attempts, 2);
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
