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
    [proxy]: resource(proxy, 'echolink-proxy', { configuration: connection },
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
      path: change?.path, op: change?.op, replacementMatched: change?.value === replacement });
    if (method !== 'PATCH' || pathname !== proxyCredentials || etag !== validator(revision)) {
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    revision++;
    return route.fulfill({ status: 202, json: { desired_revision: 'proxy-' + revision,
      _links: { self: link(proxyCredentials), 'rpt:changes': link(changes) } } });
  });
  return { reads, writes };
}

test('EchoLink proxy settings and write-only credentials follow the advertised port links', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { reads, writes } = await installProxy(page, replacement);
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  const accountSections = panel.getByRole('combobox', { name: /Settings section for.*N0CALL/ });
  await expect(accountSections.getByRole('option', { name: 'EchoLink proxy', exact: true })).toHaveCount(1);
  expect(reads).not.toContain(proxy);

  await accountSections.selectOption({ label: 'EchoLink proxy' });
  await expect(panel.getByRole('textbox', { name: 'Host', exact: true })).toHaveValue('proxy.example.invalid');
  await expect(panel.getByRole('spinbutton', { name: 'Port', exact: true })).toHaveValue('8100');
  await expect(panel.locator('input[type=password]')).toHaveCount(0);
  expect(reads).toContain(proxy);
  expect(reads).not.toContain(proxyCredentials);

  const proxySections = panel.getByRole('combobox', { name: /Settings section for.*EchoLink proxy/ });
  await proxySections.selectOption({ label: 'Credentials' });
  await expect(panel.getByText('Credential configured', { exact: true })).toBeVisible();
  await panel.getByRole('combobox', { name: /Change.*Password/ }).selectOption('replace');
  const password = panel.getByLabel('Password', { exact: true });
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).toHaveValue('');
  await password.fill(replacement);
  await panel.getByRole('button', { name: 'Review draft', exact: true }).click();
  await expect(panel.getByRole('heading', { name: 'Draft changes' })).toBeVisible();
  expect((await panel.textContent()).includes(replacement)).toBe(false);
  expect(writes).toHaveLength(0);

  await panel.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect(panel.getByText(/Desired revision.*proxy-2/)).toBeVisible();
  await expect(password).toHaveCount(0);
  expect(reads).toContain(proxyCredentials);
  expect(reads).not.toContain(directoryCredentials);
  expect(writes).toEqual([{ method: 'PATCH', pathname: proxyCredentials, etag: validator(1),
    count: 1, path: credentialSlot, op: 'replace', replacementMatched: true }]);
});
