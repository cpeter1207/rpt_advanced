import assert from 'node:assert/strict';
import test from 'node:test';
import { accessMembers } from '../src/account/service.js';

test('renders only public names and HAL targets from the access collection', () => {
  const collection = {
    url: 'https://radio.example/api/v1/access/api-keys/',
    body: { _embedded: { items: [{ name: 'Logging app', secret: 'private', _links: {
      self: { href: 'https://radio.example/api/v1/access/api-keys/opaque/' },
    } }, { name: 'Unlinked item' }] } },
  };
  const api = { links: (resource, relation) => [resource.body._links?.[relation]?.href].filter(Boolean) };
  assert.deepEqual(accessMembers(api, collection, 'name'), [
    { name: 'Logging app', target: 'https://radio.example/api/v1/access/api-keys/opaque/' },
  ]);
});
