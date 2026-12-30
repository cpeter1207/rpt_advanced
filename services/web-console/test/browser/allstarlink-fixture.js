import { readFileSync } from 'node:fs';
import { setField } from '../../src/configuration/authoring.js';
import { chooseAccountAction, installFixture, openNavigationPage, openPortConfiguration, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1';
const portRoute = api + '/configuration/ports/' + port + '/';
const protocols = portRoute + 'protocols/';
const id = '6dba1699-7a45-4e7c-9c80-55f08bd1da6c';
const changes = api + '/changes/';
const profile = name => api + '/profiles/' + name + '/';
const schema = name => api + '/schemas/' + name + '/';
const link = href => ({ href });
const effective = path => path.replace('/configuration/', '/effective/');
const described = (path, name) => ({ self: link(path), profile: link(profile(name)) });
const credentialsPath = '/configuration/credentials/password';

export function allStarLinkFixture(page, options) {
  return protocolAccountFixture(page, 'allstarlink', options);
}

export async function protocolAccountFixture(page, service, {
  configuration, replacement, passwordConfigured = true, inheritedStaticNodes, staticNodeCodecs, directoryFileSchema,
} = {}) {
  const displayName = { allstarlink: 'AllStarLink', echolink: 'EchoLink', 'phone-patch': 'PhonePatch' }[service];
  const resourceName = service === 'phone-patch' ? 'Phone patch' : displayName;
  const collection = protocols + service + '/';
  const member = collection + id + '/';
  const route = '/configuration/ports/{port}/protocols/' + service + '/';
  const collectionProfile = service + '-collection';
  const createProfile = collectionProfile + '-create';
  let revision = 1;
  let current = configuration;
  let configured = passwordConfigured;
  const etag = () => '"allstarlink-' + revision + '"';
  const writes = [];
  const write = { parameters: [{ in: 'header', name: 'If-Match', required: true }] };
  const halWrite = name => ({ ...write, requestBody: { content: {
    'application/hal+json': { schema: { $ref: schema(name) } },
  } } });
  const document = (name, properties) => ({ title: name, type: 'object', $defs, required: ['configuration'],
    properties: { configuration: { type: 'object', properties } } });
  const { processing: _processing, echolink: _echolink, ...allStarLinkFields } = $defs.allstarlink.properties;
  if (directoryFileSchema) allStarLinkFields.directory_file_contents = directoryFileSchema;
  if (staticNodeCodecs) {
    const staticNodes = $defs.allstarlinkStaticNodes;
    const node = staticNodes.additionalProperties;
    allStarLinkFields.static_nodes = { ...staticNodes, additionalProperties: { ...node, properties: {
      ...node.properties, codecs: staticNodeCodecs,
    } } };
  }
  const { proxy: _proxy, ...echoLinkFields } = $defs.echolink.properties;
  const fields = { allstarlink: allStarLinkFields, echolink: echoLinkFields, 'phone-patch': $defs.phonePatch.properties }[service];
  const schemas = {
    [collectionProfile]: document(collectionProfile, { members: { type: 'array' } }),
    [createProfile]: document(createProfile, fields),
    [service]: document(service, fields),
  };
  const fixed = {
    [api + '/']: { _links: { 'rpt:site': link(api + '/configuration/site/'),
      'rpt:ports': link(api + '/configuration/ports/'), describedby: link(api + '/openapi.json') } },
    [portRoute]: { id: port, configuration: { name: '2 m repeater', callsign: 'N0CALL/R' }, _links: {
      self: link(portRoute), 'rpt:protocols': link(protocols) } },
    [protocols]: { _links: { ['rpt:' + service]: link(collection) } },
    [api + '/openapi.json']: { servers: [{ url: api }], paths: {
      [route]: { get: {}, post: halWrite(createProfile) },
      [route + '{member}/']: { get: {}, delete: write, patch: { ...write,
        requestBody: { content: { 'application/json-patch+json': { schema: {} } } } } },
    } },
  };
  for (const [name, body] of Object.entries(schemas)) {
    fixed[profile(name)] = { profile: name, _links: { describedby: link(schema(name)) } };
    fixed[schema(name)] = body;
  }
  await installFixture(page, { resources: fixed });
  await page.route('**/api/v1/**', route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === 'GET') {
      const documents = {
        [collection]: { configuration: { members: current ? [id] : [] },
          _links: { ...described(collection, collectionProfile), item: current ? [link(member)] : [] } },
        [member]: current && { id, configuration: current, meta: { credentials: { password_configured: configured } },
          _links: { ...described(member, service), 'rpt:effective': link(effective(member)) } },
        [effective(member)]: current && { effective: {
          ...(inheritedStaticNodes && { static_nodes: inheritedStaticNodes }), ...current,
        } },
        [changes]: { status: { active_revision: 'allstarlink-' + revision, desired_revision: 'allstarlink-' + revision,
          storage: 'ready', historical_activation: 'confirmed' } },
      };
      if (!Object.hasOwn(documents, path)) return route.fallback();
      return route.fulfill({ status: documents[path] ? 200 : 404, headers: { ETag: etag() }, json: documents[path] ?? {} });
    }
    if (![collection, member].includes(path)) return route.fallback();
    if (request.headers()['if-match'] !== etag()) return route.fulfill({ status: 412, json: {} });
    const body = request.postDataJSON();
    const method = request.method();
    if (method === 'PATCH' && path === member && current) {
      const patch = body.map(edit => edit.path === credentialsPath
        ? { path: edit.path, matched: edit.value === replacement } : edit);
      writes.push({ method, patch });
      for (const edit of body) {
        if (edit.path === credentialsPath) configured = Boolean(edit.value);
        else {
          const tokens = edit.path.split('/').slice(2);
          current = setField(current, tokens, edit.op === 'remove' ? undefined : edit.value);
        }
      }
    } else if (method === 'POST' && path === collection && !current) {
      const { credentials, ...publicFields } = body.configuration;
      configured = Boolean(credentials?.password);
      current = publicFields;
      writes.push({ method, configuration: publicFields, passwordMatched: credentials?.password === replacement });
    } else return route.fulfill({ status: 405, json: {} });
    revision++;
    return route.fulfill({ status: method === 'POST' ? 201 : 202, headers: { Location: member },
      json: { desired_revision: 'allstarlink-' + revision, _links: { self: link(member), 'rpt:changes': link(changes) } } });
  });
  await page.goto('/');
  await openPortConfiguration(page);
  await openNavigationPage(page, 'Links and Phone Patch', 'Accounts');
  const title = current ? new RegExp('^Edit.*' + resourceName, 'i') : 'Add ' + displayName + ' account';
  if (current) await chooseAccountAction(page, resourceName, 'Edit');
  else await page.getByRole('button', { name: title, exact: true }).click();
  return { writes, editor: page.getByRole('dialog', { name: title, exact: true }) };
}
