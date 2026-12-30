import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, port } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const mount = '/api/v1';
const portPath = mount + '/configuration/ports/' + port + '/';
const protocols = portPath + 'protocols/';
const collection = protocols + 'echolink/';
const accountId = '6dba1699-7a45-4e7c-9c80-55f08bd1da6c';
const account = collection + accountId + '/';
const proxy = account + 'proxy/';
const effectiveProxy = proxy.replace('/configuration/', '/effective/');
const directoryCredentials = account + 'credentials/';
const proxyCredentials = proxy + 'credentials/';
const changes = mount + '/changes/';
const credentialSlot = '/configuration/credentials/password';
const validator = revision => '"echo-proxy-' + revision + '"';
const link = href => ({ href });
const profile = name => mount + '/profiles/' + name + '/';
const schema = name => mount + '/schemas/' + name + '/';
const object = properties => ({ type: 'object', properties, additionalProperties: false });
const configuration = fields => ({ ...object({ configuration: fields }), required: ['configuration'], $defs });

async function installProxy(page, replacement) {
  const { proxy: proxyFields, ...accountFields } = $defs.echolink.properties;
  const secretConfiguration = configuration(object({ credentials: proxyFields.properties.credentials }));
  const documents = {
    echolink: configuration(object(accountFields)),
    'echolink-proxy': configuration(proxyFields),
    'echolink-credentials': secretConfiguration,
    'proxy-credentials': secretConfiguration,
  };
  const resource = (path, name, body, related) => ({ ...body, _links: {
    self: link(path), profile: link(profile(name)), ...related,
  } });
  const paths = '/configuration/ports/{port}/protocols/echolink/{member}/';
  const edit = {
    get: {},
    patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { $ref: schema('json-patch') } } } },
    },
  };
  const connection = { host: 'proxy.example.invalid', port: 8100 };
  const proxyMeta = { credentials: { password_configured: true }, secrets_state: 'ready' };
  const resources = {
    [mount + '/']: { _links: { describedby: link('openapi.json'),
      'rpt:site': link('configuration/site/'), 'rpt:ports': link('configuration/ports/') } },
    [mount + '/openapi.json']: { servers: [{ url: mount }], paths: {
      [paths]: edit, [paths + 'proxy/']: edit,
      [paths + 'credentials/']: edit, [paths + 'proxy/credentials/']: edit,
    } },
    [portPath]: { id: port, configuration: { name: '2 m repeater' }, _links: { 'rpt:protocols': link('protocols/') } },
    [protocols]: { _links: { 'rpt:echolink': link('echolink/') } },
    [collection]: { configuration: { members: [accountId] }, _links: { item: [link(accountId + '/')] } },
    [account]: resource(account, 'echolink', { id: accountId,
      configuration: { callsign: 'N0CALL', node_number: 5712, transport: 'proxy' },
    }, { 'rpt:proxy': link('proxy/'), 'rpt:credentials': link('credentials/') }),
    [proxy]: resource(proxy, 'echolink-proxy', { configuration: connection, meta: proxyMeta },
      { 'rpt:effective': link(effectiveProxy), 'rpt:credentials': link('credentials/') }),
    [effectiveProxy]: { effective: connection },
    [directoryCredentials]: resource(directoryCredentials, 'echolink-credentials', {
      meta: { credentials: { password_configured: false }, secrets_state: 'ready' },
    }),
    [proxyCredentials]: resource(proxyCredentials, 'proxy-credentials', {
      meta: { credentials: { password_configured: true }, secrets_state: 'ready' },
    }),
  };
  for (const [name, document] of Object.entries(documents)) {
    resources[profile(name)] = { profile: name, _links: { describedby: link(schema(name)) } };
    resources[schema(name)] = document;
  }
  await installFixture(page);
  const reads = [];
  const writes = [];
  let revision = 1;
  await page.route('**/api/v1/**', route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      reads.push(pathname);
      if (pathname === changes) return route.fulfill({ json: { status: {
        active_revision: 'proxy-' + revision, desired_revision: 'proxy-' + revision, historical_activation: 'confirmed',
      } } });
      return Object.hasOwn(resources, pathname)
        ? route.fulfill({ headers: { ETag: validator(revision) }, json: resources[pathname] }) : route.fallback();
    }
    const body = request.postDataJSON();
    const [change] = Array.isArray(body) ? body : [];
    const etag = request.headers()['if-match'];
    writes.push({ method, pathname, etag, count: body?.length,
      path: change?.path, op: change?.op,
      ...(change?.path === credentialSlot ? { replacementMatched: change.value === replacement } : { value: change?.value }) });
    if (method !== 'PATCH' || pathname !== proxy || etag !== validator(revision)) {
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    if (change.path === '/configuration/port') connection.port = change.value;
    revision++;
    return route.fulfill({ status: 202, json: { desired_revision: 'proxy-' + revision,
      _links: { self: link(proxy), 'rpt:changes': link(changes) } } });
  });
  return { reads, writes };
}

test('EchoLink proxy settings and write-only credentials follow the advertised port links', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { reads, writes } = await installProxy(page, replacement);
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  await expect(panel.locator('details > summary').last()).toHaveText('Jitter Buffer');
  const disclosure = panel.locator('summary').filter({ hasText: /^Proxy$/ });
  await expect(disclosure.locator('..')).not.toHaveAttribute('open', '');
  expect(reads).not.toContain(proxy);
  await disclosure.press('Enter');
  const editProxy = panel.getByRole('button', { name: 'Edit Proxy', exact: true });
  await editProxy.press('Enter');

  const proxyEditor = page.getByRole('dialog', { name: /proxy/i });
  await expect(proxyEditor.getByLabel('Host', { exact: true })).toHaveValue('proxy.example.invalid');
  const portField = proxyEditor.getByLabel('Port', { exact: true });
  await expect(portField).toHaveValue('8100');
  const password = proxyEditor.getByLabel('Password', { exact: true });
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).not.toHaveValue('');
  expect(reads).toContain(proxy);

  await portField.fill('8101');
  const save = proxyEditor.getByRole('button', { name: 'Save', exact: true });
  await save.click();
  await expect.poll(() => writes.length).toBe(1);
  expect(writes[0]).toEqual({ method: 'PATCH', pathname: proxy, etag: validator(1), count: 1,
    path: '/configuration/port', op: 'replace', value: 8101 });
  await expect(save).toBeDisabled();
  await password.fill(replacement);
  expect((await proxyEditor.textContent()).includes(replacement)).toBe(false);
  await save.click();
  await expect.poll(() => writes.length).toBe(2);
  expect(writes[1]).toEqual({ method: 'PATCH', pathname: proxy, etag: validator(2), count: 1,
    path: credentialSlot, op: 'replace', replacementMatched: true });
  await expect(password).not.toHaveValue(replacement);
  await expect(password).toBeEnabled();
  await page.keyboard.press('Escape');
  await expect(proxyEditor).toHaveCount(0);
  await expect(panel).toBeVisible();
  await expect(editProxy).toBeFocused();

  await editProxy.press('Enter');
  await expect(portField).toHaveValue('8101');
  await expect(password).not.toHaveValue(replacement);
  expect(writes).toHaveLength(2);
  expect(reads).not.toContain(directoryCredentials);
});
