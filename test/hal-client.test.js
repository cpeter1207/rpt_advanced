import assert from 'node:assert/strict';
import test from 'node:test';
import { createHalClient, HalError } from '../src/hal/client.js';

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

test('login responses retire the current authorization without following redirects', async () => {
  for (const status of [401, 302]) {
    let expired = 0;
    const api = createHalClient({ origin, onUnauthorized: () => expired++,
      fetcher: async () => new Response('', { status }) });
    await assert.rejects(api.get('/api/'), { code: 'unauthorized' });
    assert.equal(expired, 1);
  }
});
