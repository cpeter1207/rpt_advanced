import assert from 'node:assert/strict';
import { setImmediate } from 'node:timers/promises';
import test from 'node:test';
import { createSettingsPreview, previewCollection } from '../src/configuration/preview.js';
import { createHalClient } from '../src/hal/client.js';

const origin = 'https://console.test';
const sectionPath = '/api/v1/configuration/ports/fixture/rx/audio/';
const collectionPath = sectionPath + 'preview/';
const collection = origin + collectionPath;
const base = '"saved"';
const settings = value => ({ base_etag: base, configuration: { input_gain_db: value } });

function fixture(context, fault) {
  context.mock.timers.enable({ apis: ['setTimeout'] });
  const writes = [];
  const notices = [];
  const reads = [];
  let revision = 0;
  let member;
  let valid = true;
  const api = createHalClient({ origin, csrfToken: 'fixture-csrf', fetcher: async (url, request) => {
    const path = new URL(url).pathname;
    const { headers, method } = request;
    const reply = (status, body, etag) => new Response(status === 204 ? null : JSON.stringify(body), {
      status, headers: etag ? { ETag: etag } : {},
    });
    if (path === '/api/v1/openapi.json') {
      return reply(200, { paths: { [collectionPath + '{preview}/']: {
        put: { parameters: [{ in: 'header', name: 'If-Match' }, { in: 'header', name: 'If-None-Match' }],
          requestBody: { content: { 'application/hal+json': {} } } },
        delete: { parameters: [{ in: 'header', name: 'If-Match', required: true }] },
      } } });
    }
    assert.match(path.slice(collectionPath.length), /^[0-9a-f-]{36}\/$/u);
    if (method === 'GET') {
      reads.push(path);
      return member ? reply(200, { phase: member.phase ?? 'applied' }, member.etag) : reply(404, { error: 'not_found' });
    }
    const write = {
      method, path, match: headers.get('if-match'), none: headers.get('if-none-match'),
      media: headers.get('content-type'), csrf: headers.get('x-csrf-token'),
      body: request.body === undefined ? undefined : JSON.parse(request.body),
    };
    writes.push(write);
    const overridden = await fault?.(write, writes.length, (phase = 'applied') => {
      member = { phase, etag: '"preview-' + (phase === 'restoring' ? 'restoring' : '1') + '"' };
    });
    if (overridden) return overridden;
    if (method === 'DELETE') {
      assert.equal(write.match, member?.etag);
      member = undefined;
      return reply(204);
    }
    if (member) assert.equal(write.match, member.etag);
    else assert.equal(write.none, '*');
    member = { etag: '"preview-' + ++revision + '"' };
    return reply(200, { phase: 'applied', lease_seconds: 60 }, member.etag);
  } });
  const entry = { url: origin + '/api/v1/', body: { _links: { describedby: { href: 'openapi.json' } } } };
  const handle = createSettingsPreview({ api, entry, collection, report: message => notices.push(message),
    canApply: () => valid });
  const flush = () => setImmediate();
  const tick = async milliseconds => {
    context.mock.timers.tick(milliseconds);
    await flush();
  };
  return { api, handle, writes, reads, notices, tick, setValid: value => { valid = value; }, hasMember: () => Boolean(member) };
}

test('preview resolves only an advertised hierarchical same-origin collection', () => {
  const api = createHalClient({ origin });
  const section = href => ({ url: origin + sectionPath, body: { _links: { 'rpt:preview': { href } } } });
  assert.equal(previewCollection(api, section('preview/')), collection);
  for (const href of [undefined, 'https://else.test/preview/', 'preview/?target=other', 'preview', 'preview/#other']) {
    assert.equal(previewCollection(api, section(href)), undefined);
  }
});

test('preview debounces valid local settings and renews the same member conditionally', async context => {
  const { handle, writes, notices, tick, setValid, hasMember } = fixture(context);
  handle.update(settings(-4));
  await tick(100);
  handle.update(settings(-3));
  await tick(249);
  assert.equal(writes.length, 0);
  await tick(1);
  assert.equal(writes.length, 1);
  assert.deepEqual(writes[0], { method: 'PUT', path: writes[0].path, match: null,
    none: '*', media: 'application/hal+json', csrf: 'fixture-csrf', body: settings(-3) });
  assert.equal(notices.at(-1), 'config-preview-active');
  await tick(30000);
  assert.deepEqual(writes[1], { ...writes[0], match: '"preview-1"', none: null });
  handle.update(settings(-1));
  setValid(false);
  await tick(250);
  assert.equal(writes[2].method, 'DELETE');
  assert.equal(writes[2].match, '"preview-2"');
  assert.equal(notices.at(-1), null);
  assert.equal(hasMember(), false);
});

test('discard serializes behind an acknowledged in-flight apply and restores the returned ETag', async context => {
  const gate = Promise.withResolvers();
  const { handle, writes, tick, hasMember } = fixture(context, async (request, count) => {
    if (request.method === 'PUT' && count === 1) await gate.promise;
  });
  handle.update(settings(-8));
  await tick(250);
  assert.equal(writes.length, 1);
  const stopped = handle.clear();
  await tick(250);
  assert.equal(writes.length, 1);
  gate.resolve();
  await stopped;
  assert.deepEqual(writes.map(write => [write.method, write.match]), [['PUT', null], ['DELETE', '"preview-1"']]);
  assert.equal(hasMember(), false);
});

test('Save waits for an in-flight preview and leaves restoration to the durable endpoint', async context => {
  const gate = Promise.withResolvers();
  const { handle, writes, notices, tick } = fixture(context, async (_, count) => {
    if (count === 1) await gate.promise;
  });
  handle.update(settings(-4));
  await tick(250);
  const result = { status: 202 };
  const save = handle.save(() => {
    assert.equal(writes.length, 1);
    return result;
  });
  gate.resolve();
  assert.equal(await save, result);
  await handle.clear();
  assert.deepEqual(writes.map(write => write.method), ['PUT']);
  assert.equal(notices.at(-1), null);
});

test('discard reads the member validator when its applied response was lost', async context => {
  const { handle, writes, reads, notices, tick, hasMember } = fixture(context, (_, count, accept) => {
    if (count === 1) {
      accept();
      throw new Error('network disconnected');
    }
  });
  handle.update(settings(-7));
  await tick(250);
  assert.equal(notices.at(-1), 'config-preview-failed');
  await handle.clear();
  assert.deepEqual(reads, [writes[0].path]);
  assert.equal(writes[1].match, '"preview-1"');
  assert.equal(hasMember(), false);
});

test('busy and stale preview writes report local warnings without retrying or saving', async context => {
  const { handle, writes, notices, tick } = fixture(context, (_, count) =>
    new Response(JSON.stringify({ error: 'conflict' }), { status: count === 1 ? 409 : 412 }));
  handle.update(settings(-7));
  await tick(250);
  assert.equal(notices.at(-1), 'config-preview-busy');
  await tick(30000);
  assert.equal(writes.length, 1);
  handle.update(settings(-8));
  await tick(250);
  assert.equal(notices.at(-1), 'config-preview-stale');
  assert.deepEqual(writes.map(write => write.path), [writes[0].path, writes[0].path]);
});

test('an unconfirmed restoration uses member GET before the next conditional DELETE', async context => {
  const { handle, writes, reads, notices, tick, hasMember } = fixture(context, (request, count) => {
    if (request.method === 'DELETE' && count === 2) {
      return new Response(JSON.stringify({ error: 'unavailable' }), { status: 503 });
    }
  });
  handle.update(settings(-4));
  await tick(250);
  await handle.clear();
  assert.equal(notices.at(-1), 'config-preview-restore-failed');
  assert.equal(hasMember(), true);
  await handle.clear();
  assert.deepEqual(reads, [writes[0].path]);
  assert.equal(writes[2].match, '"preview-1"');
  assert.equal(notices.at(-1), null);
  assert.equal(hasMember(), false);
});

test('discard retries only the same member when expiry changes the applied validator', async context => {
  const { handle, writes, reads, notices, tick, hasMember } = fixture(context, (request, count, accept) => {
    if (request.method === 'DELETE' && count === 2) {
      accept('restoring');
      return new Response(JSON.stringify({ error: 'precondition_failed' }), { status: 412 });
    }
  });
  handle.update(settings(-4));
  await tick(250);
  await handle.clear();
  assert.deepEqual(reads, [writes[0].path]);
  assert.deepEqual(writes.slice(1).map(write => [write.path, write.match]), [
    [writes[0].path, '"preview-1"'], [writes[0].path, '"preview-restoring"'],
  ]);
  assert.equal(notices.at(-1), null);
  assert.equal(hasMember(), false);
});

test('a restoring GET validator cannot be used to apply a draft but can release a lost acknowledgement', async context => {
  const { handle, writes, reads, tick, hasMember } = fixture(context, (_, count, accept) => {
    if (count === 1) {
      accept('restoring');
      throw new Error('lost acknowledgment');
    }
  });
  handle.update(settings(-4));
  await tick(250);
  handle.update(settings(-8));
  await tick(250);
  assert.equal(writes.length, 1);

  await handle.clear();
  assert.deepEqual(reads, [writes[0].path, writes[0].path]);
  assert.deepEqual(writes.slice(1).map(write => [write.method, write.match]), [['DELETE', '"preview-restoring"']]);
  assert.equal(hasMember(), false);
});
