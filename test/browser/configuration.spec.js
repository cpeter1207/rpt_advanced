import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask, openNavigationPage, openPortConfiguration } from './fixture.js';

const mount = '/api/v1';
const sitePath = mount + '/configuration/site/';
const radioPath = sitePath + 'radio/';
const audioPath = sitePath + 'rx/audio/';
const portsPath = mount + '/configuration/ports/';
const portId = '23c18c72-3313-453c-a51b-c1ff0591cdb7';
const portPath = portsPath + portId + '/';
const interfacePath = portPath + 'interface/';
const effectiveInterface = interfacePath.replace('/configuration/', '/effective/');
const effectiveSite = sitePath.replace('/configuration/', '/effective/');
const effectivePort = portPath.replace('/configuration/', '/effective/');
const portStatusPath = mount + '/status/ports/' + portId + '/';
const changesPath = mount + '/changes/';
const profilePath = name => mount + '/profiles/' + name + '/';
const schemaPath = name => mount + '/schemas/' + name + '/';
const link = href => ({ href });
const object = properties => ({ type: 'object', properties, additionalProperties: false });
const configuration = (schema) => ({ ...object({ configuration: schema }), required: ['configuration'] });
const validator = revision => '"fixture-' + revision + '"';
const write = (type, schema) => ({
  parameters: [{ in: 'header', name: 'If-Match', required: true }],
  ...(type && { requestBody: { content: { [type]: schema ? { schema: { $ref: schemaPath(schema) } } : {} } } }),
});

async function installAuthoring(page, { stale = false, changes, audioReadStatus, effectiveAudioStatus, patchAudio = true,
  normalizeAudio = value => value, configuredPort = false, beforePortRead, denyAudioWrite = false, generalRadio = false, changeRadioAfterSiteWrite = false,
  uncertainAudioWrite = false, beforeAudioReceipt, receiptRevision, portReceiptLocation,
  removePortOnInterfaceSave = false } = {}) {
  const calls = [];
  let revision = 1;
  let siteName = 'Fixture station';
  let audio = { enabled: true, input_gain_db: 1 };
  let duplex = 'half';
  let gpio = { clip_led_pin: null };
  let port = configuredPort ? { key: 'fixture-port', configuration: { name: 'Fixture port', inherit_from: 'site' } } : null;
  const portBody = configuration({
    ...object({ name: { type: 'string', minLength: 1 }, inherit_from: { const: 'site' } }),
    required: ['name', 'inherit_from'],
  });
  const schemas = {
    site: configuration({ ...object({ name: { type: 'string', minLength: 1 } }), required: ['name'] }),
    'rx-audio': configuration(object({
      enabled: { type: 'boolean' },
      input_gain_db: { type: 'number', minimum: -20, maximum: 20 },
    })),
    'port-collection': configuration(object({ members: { type: 'array', items: { type: 'string', format: 'uuid' } } })),
    'port-collection-create': { ...portBody, properties: { ...portBody.properties, key: { type: 'string', minLength: 1 } },
      required: ['key', 'configuration'] },
    port: portBody,
  };
  const media = 'application/hal+json';
  const paths = {
    '/configuration/site/': { get: {}, patch: write('application/json-patch+json') },
    '/configuration/site/radio/': { get: {}, patch: write('application/json-patch+json') },
    '/configuration/site/rx/audio/': { get: {}, put: write(media, 'rx-audio'),
      ...(patchAudio && { patch: write('application/json-patch+json') }),
    },
    '/configuration/ports/{port}/interface/': { get: {}, patch: write('application/json-patch+json') },
    '/configuration/ports/': { get: {}, post: write(media, 'port-collection-create') },
    '/configuration/ports/{port}/': { get: {}, patch: write('application/json-patch+json'), delete: write() },
  };
  function receipt(self, up) {
    return { desired_revision: receiptRevision ?? 'fixture-' + revision,
      _links: { self: link(self), up: link(up), 'rpt:changes': link(changesPath) } };
  }
  const metadata = () => ({ configuration_revision: 'fixture-' + revision });
  const resources = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), describedby: link('openapi.json') } }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths }),
    [sitePath]: () => ({ configuration: { name: siteName }, meta: metadata(), _links: {
      self: link(sitePath), profile: link(profilePath('site')), 'rpt:sections': [link('rx/audio/'), link('interface/')],
      ...(generalRadio && { 'rpt:radio': link(radioPath) }),
      'rpt:rx-audio': link('rx/audio/'), 'rpt:interface': link('interface/'), 'rpt:effective': link(effectiveSite),
    } }),
    [radioPath]: () => ({ configuration: { duplex_mode: duplex }, meta: metadata(), _links: {
      self: link(radioPath), profile: link(profilePath('radio')), 'rpt:effective': link('/api/v1/effective/site/radio/'),
    } }),
    [mount + '/effective/site/radio/']: () => ({ effective: { duplex_mode: duplex }, meta: metadata() }),
    [effectiveSite]: () => ({ effective: { name: siteName }, meta: metadata() }),
    [audioPath]: () => ({ configuration: audio, _links: {
      self: link(audioPath), profile: link(profilePath('rx-audio')),
      'rpt:effective': link(mount + '/effective/site/rx/audio/'),
    } }),
    [mount + '/effective/site/rx/audio/']: () => ({ effective: { enabled: false, input_gain_db: 0, ...audio },
      meta: { sources: { '/configuration/enabled': { kind: 'resource', href: audioPath } } }, _links: {} }),
    [interfacePath]: () => port && ({ configuration: { gpio }, _links: {
      self: link(interfacePath), profile: link(profilePath('interface')), 'rpt:effective': link(effectiveInterface),
    } }),
    [effectiveInterface]: () => port && ({ effective: { gpio: { clip_led_pin: 2, ...gpio } } }),
    [portsPath]: () => ({ configuration: { members: port ? [portId] : [] }, _links: {
      self: link(portsPath), profile: link(profilePath('port-collection')),
      item: port ? [link(portPath)] : [],
    } }),
    [portPath]: () => port && ({ ...port, id: portId, meta: metadata(), _links: {
      self: link(portPath), profile: link(profilePath('port')), 'rpt:interface': link(interfacePath),
      'rpt:effective': link(effectivePort), 'rpt:status': link(portStatusPath),
    } }),
    [effectivePort]: () => port && ({ effective: port.configuration, meta: metadata() }),
    [portStatusPath]: () => port && ({ _links: {} }),
    [changesPath]: () => changes ? changes(revision) : ({ status: { active_revision: 'fixture-' + revision,
      desired_revision: 'fixture-' + revision, storage: 'ready', historical_activation: 'confirmed' } }),
  };
  const schema = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  schemas.radio = configuration(object({ duplex_mode: schema.$defs.radio.properties.duplex_mode }));
  schemas.interface = configuration(object({ gpio: schema.$defs.interface.properties.gpio }));
  for (const [profile, schema] of Object.entries(schemas)) {
    resources[schemaPath(profile)] = () => ({ ...schema, title: profile });
    resources[profilePath(profile)] = () => ({ profile, _links: { describedby: link(schemaPath(profile)) } });
  }
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      if (pathname === portsPath) await beforePortRead?.(revision);
      const failure = (pathname === audioPath && audioReadStatus?.(revision))
        || (pathname === mount + '/effective/site/rx/audio/' && effectiveAudioStatus?.(revision));
      if (failure) return route.fulfill({ status: failure, json: { error: failure === 403 ? 'forbidden' : 'storage_fault' } });
      const body = resources[pathname]?.();
      return route.fulfill({ status: body ? 200 : 404, headers: { ETag: validator(revision) }, json: body ?? {} });
    }
    const body = request.postDataJSON();
    const etag = request.headers()['if-match'];
    calls.push({ method, pathname, body, etag, csrf: request.headers()['x-csrf-token'] });
    if (stale && revision === 1) {
      audio = { ...audio, input_gain_db: 2 };
      revision++;
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    if (method === 'PATCH' && pathname === interfacePath && removePortOnInterfaceSave) {
      port = null;
      revision++;
      return route.fulfill({ status: 404, contentType: media, json: {
        error: 'not_found', _links: {
          self: link(interfacePath), profile: link(profilePath('interface')),
          curies: [{ name: 'rpt', href: mount + '/rels/{rel}/', templated: true }],
        },
      } });
    }
    if (etag !== validator(revision)) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    if (method === 'PATCH' && pathname === radioPath) {
      duplex = body[0].value;
      revision++;
      return route.fulfill({ status: 202, json: receipt(radioPath, sitePath) });
    }
    if (method === 'PATCH' && pathname === sitePath) {
      siteName = body.find(change => change.path === '/configuration/name').value.replace(/\s+/g, ' ');
      if (changeRadioAfterSiteWrite) duplex = 'full';
      revision++;
      return route.fulfill({ status: 202, json: receipt(sitePath, mount + '/') });
    }
    if ((method === 'PATCH' || method === 'PUT') && pathname === audioPath) {
      if (denyAudioWrite) return route.fulfill({ status: 403, json: { error: 'forbidden' } });
      if (method === 'PUT') audio = body.configuration;
      else for (const { op, path, value } of body) {
        const key = path.split('/').at(-1);
        if (op === 'remove') delete audio[key];
        else audio[key] = value;
      }
      revision++;
      audio = normalizeAudio(audio);
      if (uncertainAudioWrite) return route.fulfill({ status: 503, contentType: media, json: {
        error: 'durability_unknown', _links: {
          self: link(audioPath), profile: link(profilePath('rx-audio')),
          curies: [{ name: 'rpt', href: mount + '/rels/{rel}/', templated: true }],
        },
      } });
      await beforeAudioReceipt?.();
      return route.fulfill({ status: 202, json: receipt(audioPath, sitePath) });
    }
    if (method === 'PATCH' && pathname === interfacePath) {
      const [{ op, value }] = body;
      gpio = op === 'remove' ? {} : { clip_led_pin: value };
      revision++;
      return route.fulfill({ status: 202, json: receipt(interfacePath, portPath) });
    }
    if (method === 'PATCH' && pathname === portPath && port) {
      port.configuration.name = body.find(change => change.path === '/configuration/name').value.replace(/\s+/g, ' ');
      revision++;
      return route.fulfill({ status: 202, json: receipt(portPath, portsPath),
        ...(portReceiptLocation && { headers: { Location: portReceiptLocation } }) });
    }
    if (method === 'POST' && pathname === portsPath) {
      port = body;
      revision++;
      return route.fulfill({ status: 201, headers: { Location: portPath }, json: receipt(portPath, portsPath) });
    }
    if (method === 'DELETE' && pathname === portPath) {
      port = null;
      revision++;
      return route.fulfill({ status: 202, json: receipt(portsPath, mount + '/') });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });
  return calls;
}

test('General shares its actions across the station and radio drafts', async ({ page }) => {
  const calls = await installAuthoring(page, { generalRadio: true });
  await page.goto('/?view=configuration');
  const name = page.getByRole('textbox', { name: 'Site display name' });
  const duplex = page.getByRole('combobox', { name: 'Duplex mode', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const discard = page.getByRole('button', { name: 'Discard draft', exact: true });
  const reset = page.getByRole('button', { name: 'Reset to Defaults', exact: true });
  await expect(duplex.locator('option:checked')).toHaveText('Half duplex');
  for (const control of [save, discard, reset]) await expect(control).toHaveCount(1);
  await name.fill('Repeater annex');
  await duplex.selectOption({ label: 'Full duplex' });
  await discard.click();
  await expect(name).toHaveValue('Fixture station');
  await expect(duplex.locator('option:checked')).toHaveText('Half duplex');
  await name.fill('Unsaved station');
  await reset.click();
  await expect(name).toHaveValue('Fixture station');
  await discard.click();
  expect(calls).toHaveLength(0);
  await name.fill('Repeater annex');
  await duplex.selectOption({ label: 'Full duplex' });
  await save.click();
  await expect(save).toBeDisabled();
  await expect(page.getByRole('banner').getByText('Repeater annex', { exact: true })).toBeVisible();
  await expect.poll(() => calls.map(({ pathname, etag }) => [pathname, etag])).toEqual([
    [sitePath, validator(1)], [radioPath, validator(2)],
  ]);
  await expect(duplex.locator('option:checked')).toHaveText('Full duplex');
  await expect(save).toBeFocused();
  await reset.click();
  await save.click();
  await expect.poll(() => calls.at(-1).body).toEqual([{ op: 'remove', path: '/configuration/duplex_mode' }]);
});

test('General validates both drafts and preserves the radio conflict after a successful site write', async ({ page }) => {
  const calls = await installAuthoring(page, { generalRadio: true, changeRadioAfterSiteWrite: true });
  await page.goto('/?view=configuration');
  const name = page.getByRole('textbox', { name: 'Site display name' });
  const duplex = page.getByRole('combobox', { name: 'Duplex mode', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await duplex.selectOption({ label: 'Full duplex' });
  await name.fill('');
  await save.click();
  await expect(name).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);
  await name.fill('Annex');
  await name.press('Enter');
  await expect(page.getByRole('button', { name: 'Review draft against current values' })).toBeVisible();
  await expect(page.getByRole('banner').getByText('Annex', { exact: true })).toBeVisible();
  await expect(duplex.locator('option:checked')).toHaveText('Full duplex');
  expect(calls.map(({ pathname, etag }) => [pathname, etag])).toEqual([
    [sitePath, validator(1)], [radioPath, validator(1)],
  ]);
});

test('saving the site name updates the header and title from controller readback', async ({ page }) => {
  const calls = await installAuthoring(page);
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'General', 'Site settings');
  const name = panel.getByRole('textbox', { name: 'Site display name', exact: true });
  const banner = page.getByRole('banner');
  await expect(name).toHaveValue('Fixture station');
  await expect(page).toHaveTitle('General | Fixture station');

  const draftName = 'Fixture  station annex';
  const savedName = 'Fixture station annex';
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await name.fill(draftName);
  await expect(save).toBeEnabled();
  await expect(panel.getByRole('button', { name: 'Review draft', exact: true })).toHaveCount(0);
  await expect(banner.getByText('Fixture station', { exact: true })).toBeVisible();
  expect(calls).toHaveLength(0);
  await save.press('Enter');

  await expect(name).toHaveValue(savedName);
  await expect(banner.getByText(savedName, { exact: true })).toBeVisible();
  await expect(page.getByText(/Editing .*Fixture station annex/)).toBeVisible();
  await expect(page).toHaveTitle('General | ' + savedName);
  await expect(page.getByText(/Desired revision.*fixture-2.*was saved/)).toHaveCount(1);
  expect(calls).toEqual([{
    method: 'PATCH', pathname: sitePath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/name', value: draftName }],
  }]);
  await openNavigationPage(page, 'Home');
  await expect(page).toHaveTitle('Home | ' + savedName);
});

for (const [scopeId, settings] of [[portId, 'Port settings'], ['site', 'Controller ports']]) {
  test('saving a port name from ' + settings + ' refreshes the scope label', async ({ page }) => {
    const calls = await installAuthoring(page, { configuredPort: true });
    const readback = Promise.withResolvers();
    const requested = [];
    let saving = false;
    page.on('request', request => {
      if (request.method() === 'GET') requested.push(new URL(request.url()).pathname);
    });
    await page.route('**' + portPath, async route => {
      if (saving && route.request().method() === 'GET') await readback.promise;
      await route.fallback();
    });

    const fromCollection = scopeId === 'site';
    const url = '/?view=configuration' + (fromCollection ? '&task=ports' : '&port=' + portId);
    await page.goto(url);
    const workspace = page.getByRole('main').locator('.workspace-page');
    if (fromCollection) await workspace.getByRole('button', { name: /^Edit.*Fixture port/ }).click();
    const panel = fromCollection ? page.getByRole('dialog') : workspace;
    const name = panel.getByRole('textbox', { name: 'Port display name', exact: true });
    const operatorFocus = fromCollection ? panel.getByRole('button', { name: 'Close', exact: true })
      : page.getByRole('link', { name: 'Home', exact: true });
    await expect(name).toHaveValue('Fixture port');
    if (scopeId === portId) await expect.poll(() => requested.filter(path => path === portStatusPath).length).toBe(1);

    const draft = 'North  ridge port';
    await name.fill(draft);
    const beforeSave = requested.length;
    saving = true;
    try {
      await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
      await expect.poll(() => requested.slice(beforeSave).includes(portPath)).toBe(true);
      await operatorFocus.focus();
      await expect(name).toHaveValue(draft);
    } finally {
      readback.resolve();
    }

    await expect(name).toHaveValue('North ridge port');
    await expect(operatorFocus).toBeFocused();
    await expect(page).toHaveURL(new URL(url, page.url()).href);
    await expect(page).toHaveTitle((fromCollection ? 'General · Controller ports' : 'General') + ' | Fixture station');
    if (fromCollection) await expect(panel).toHaveAccessibleName('North ridge port');
    else await expect(page.getByText(/Editing .*North ridge port/)).toBeVisible();
    expect(requested.slice(beforeSave).filter(path => [portsPath, portPath, portStatusPath].includes(path))).toEqual([portPath]);
    expect(calls).toEqual([{
      method: 'PATCH', pathname: portPath, etag: validator(1), csrf: undefined,
      body: [{ op: 'replace', path: '/configuration/name', value: draft }],
    }]);
    if (fromCollection) await panel.getByRole('button', { name: 'Close', exact: true }).click();
    await openNavigationPage(page, 'Home');
    await expect(page.getByRole('group', { name: 'North ridge port', exact: true })).toBeVisible();
    await expect(page.getByRole('group', { name: 'Fixture port', exact: true })).toHaveCount(0);
  });
}

test('a save accepts the HAL receipt when a proxy supplies an unusable Location', async ({ page }) => {
  const portReceiptLocation = 'https://internal.invalid' + portPath;
  const calls = await installAuthoring(page, { configuredPort: true, portReceiptLocation });
  const outside = [];
  await page.route('https://internal.invalid/**', route => {
    outside.push(route.request().method());
    return route.abort();
  });
  await page.goto('/?view=configuration&port=' + portId);
  const panel = await openConfigurationTask(page, 'General', 'Port settings');
  const name = panel.getByRole('textbox', { name: 'Port display name', exact: true });
  await expect(name).toHaveValue('Fixture port');

  await name.fill('North  ridge port');
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');

  await expect(name).toHaveValue('North ridge port');
  expect(new URL(page.url()).searchParams.get('port')).toBe(portId);
  await expect(page.getByText(/Desired revision.*fixture-2.*was saved/)).toHaveCount(1);
  expect(outside).toEqual([]);
  expect(calls).toEqual([{
    method: 'PATCH', pathname: portPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/name', value: 'North  ridge port' }],
  }]);
});

test('returning after an accepted port rename refreshes the scope label without another write', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true });
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  let holdReadback = false;
  let portReads = 0;
  await page.route('**' + portPath, async route => {
    if (route.request().method() === 'GET') {
      portReads++;
      if (holdReadback) {
        requested.resolve();
        await release.promise;
      }
    }
    await route.fallback();
  });

  await page.goto('/?view=configuration&port=' + portId);
  const panel = await openConfigurationTask(page, 'General', 'Port settings');

  const name = panel.getByRole('textbox', { name: 'Port display name', exact: true });
  const draft = 'North  ridge port';
  await name.fill(draft);
  holdReadback = true;
  try {
    await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await requested.promise;
    await Promise.all([
      page.waitForEvent('requestfailed', request => request.method() === 'GET' && new URL(request.url()).pathname === portPath),
      openNavigationPage(page, 'Home'),
    ]);
    await expect(page.getByRole('heading', { name: 'Home', level: 1 })).toBeVisible();
    await expect(page.getByText(/Desired revision.*was saved/)).toHaveCount(0);
  } finally {
    holdReadback = false;
    release.resolve();
  }

  const readsBeforeReturn = portReads;
  await openPortConfiguration(page, 'Fixture port');
  await expect(name).toHaveValue('North ridge port');
  expect(new URL(page.url()).searchParams.get('port')).toBe(portId);
  expect(portReads - readsBeforeReturn).toBe(1);
  expect(calls).toEqual([{
    method: 'PATCH', pathname: portPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/name', value: draft }],
  }]);
});

test('sparse patch survives stale ETag and needs deliberate review against current values', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: true });
  const firstToken = '41'.repeat(16);
  const secondToken = '93'.repeat(16);
  await page.addInitScript(token => {
    Object.defineProperty(document, 'cookie', { writable: true, value: '__Host-rpt-csrf=' + token });
  }, firstToken);
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  await page.getByRole('checkbox', { name: 'Enable receive audio' }).uncheck();
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByRole('alert')).toContainText('changed after you opened');
  await expect(page.getByText('/configuration/input_gain_db')).toBeVisible();
  await page.getByRole('button', { name: 'Review draft against current values' }).click();
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).not.toBeChecked();
  await expect(page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveValue('2');
  expect(calls).toHaveLength(1);
  await page.evaluate(token => { document.cookie = '__Host-rpt-csrf=' + token; }, secondToken);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText(/Active revision.*fixture-3/)).toBeVisible();
  expect(calls.map(({ body, etag }) => ({ body, etag }))).toEqual(['"fixture-1"', '"fixture-2"'].map(etag => ({
    etag, body: [{ op: 'replace', path: '/configuration/enabled', value: false }],
  })));
  await page.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await expect(page.getByText('The controller will resolve this default when you save.')).toHaveCount(2);
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).toHaveCount(0);
  await expect(page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveCount(0);
  expect(calls).toHaveLength(2);
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText(/Active revision.*fixture-4/)).toBeVisible();
  expect(calls[2].body).toEqual([
    { op: 'remove', path: '/configuration/enabled' },
    { op: 'remove', path: '/configuration/input_gain_db' },
  ]);
  expect(calls.map(({ csrf }) => csrf)).toEqual([firstToken, secondToken, secondToken]);
});

async function saveAudioChange(page) {
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  await page.getByRole('checkbox', { name: 'Enable receive audio' }).uncheck();
  await page.getByRole('button', { name: 'Save' }).click();
}

test('a denied settings save focuses the alert and leaves the draft open', async ({ page }) => {
  const calls = await installAuthoring(page, { denyAudioWrite: true });
  await saveAudioChange(page);

  const denied = page.getByRole('alert').getByText('The controller denied this request.', { exact: true });
  await expect(denied).toBeFocused();
  const enable = page.getByRole('checkbox', { name: 'Enable receive audio', exact: true });
  await expect(enable).toBeEnabled();
  await expect(enable).not.toBeChecked();
  await expect(page.getByText(/Desired revision.*was saved/)).toHaveCount(0);
  expect(calls).toEqual([{
    method: 'PATCH', pathname: audioPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/enabled', value: false }],
  }]);
});

test('a server-rejected Save explains recovery and preserves the draft', async ({ page }) => {
  const calls = await installAuthoring(page);
  const rejected = [];
  await page.route('**' + audioPath, async route => {
    const request = route.request();
    if (request.method() !== 'PATCH' || rejected.length) return route.fallback();
    rejected.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
    return route.fulfill({ status: 422, json: { error: 'invalid_resource' } });
  });

  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const gain = panel.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await gain.fill('-16');
  await save.press('Enter');

  const alert = page.getByRole('alert');
  const recovery = alert.getByText(
    'The controller could not accept this request. Check the values and related settings, then try again.',
    { exact: true },
  );
  await expect(recovery).toBeFocused();
  await expect(alert.getByRole('link')).toHaveCount(0);
  await expect(gain).toHaveValue('-16');
  expect(rejected).toEqual([{ etag: validator(1), body: [
    { op: 'replace', path: '/configuration/input_gain_db', value: -16 },
  ] }]);
  expect(calls).toHaveLength(0);

  await gain.fill('-8');
  expect(calls).toHaveLength(0);
  await save.press('Enter');
  await expect.poll(() => calls).toEqual([{
    method: 'PATCH', pathname: audioPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/input_gain_db', value: -8 }],
  }]);
  await expect(page.getByText(/Active revision.*fixture-2/)).toBeVisible();
  await expect(alert).toHaveCount(0);
});

test('changing scope while a save response is held preserves the controller commit', async ({ page }) => {
  const committed = Promise.withResolvers();
  const releaseReceipt = Promise.withResolvers();
  const calls = await installAuthoring(page, { configuredPort: true, beforeAudioReceipt: () => {
    committed.resolve();
    return releaseReceipt.promise;
  } });
  const receipt = page.getByText(/Desired revision.*was saved/);
  try {
    await saveAudioChange(page);
    await committed.promise;
    await Promise.all([
      page.waitForEvent('requestfailed', request => request.method() === 'PATCH' && new URL(request.url()).pathname === audioPath),
      openPortConfiguration(page, 'Fixture port'),
    ]);
    await expect(page.getByRole('heading', { name: 'Port settings', exact: true })).toBeVisible();
  } finally {
    releaseReceipt.resolve();
  }
  await expect(receipt).toHaveCount(0);
  await expect(page.getByRole('alert')).toHaveCount(0);

  await openNavigationPage(page, 'Home');
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  await expect(panel.getByRole('checkbox', { name: 'Enable receive audio', exact: true })).not.toBeChecked();
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(calls).toEqual([{
    method: 'PATCH', pathname: audioPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/enabled', value: false }],
  }]);
});

test('a save with uncertain durability can be checked against current settings without another write', async ({ page }) => {
  const calls = await installAuthoring(page, { uncertainAudioWrite: true });
  await saveAudioChange(page);

  const warning = page.getByRole('alert').getByText(
    'The controller could not confirm the saved state. Review the current configuration before trying again.',
    { exact: true });
  await expect(warning).toBeFocused();
  await expect(page.getByText(/Desired revision.*was saved/)).toHaveCount(0);
  await openNavigationPage(page, 'Home');
  await expect(page.getByRole('heading', { name: 'Home', exact: true })).toBeVisible();
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  await expect(panel.getByRole('checkbox', { name: 'Enable receive audio', exact: true })).not.toBeChecked();
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(calls).toHaveLength(1);
});

test('a stale save blocks another write until the current settings can be reviewed', async ({ page }) => {
  let readable = false;
  const calls = await installAuthoring(page, { stale: true, audioReadStatus: revision => revision > 1 && !readable ? 503 : undefined });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const enable = page.getByRole('checkbox', { name: 'Enable receive audio' });
  await enable.uncheck();
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await save.press('Enter');
  await expect(page.getByRole('alert')).toContainText('The configuration changed and the current values could not be read.');
  await expect(save).toBeDisabled();
  await expect(enable).not.toBeChecked();
  expect(calls).toHaveLength(1);

  readable = true;
  await page.getByRole('button', { name: 'Read current settings' }).press('Enter');
  const reviewCurrent = page.getByRole('button', { name: 'Review draft against current values' });
  await expect(reviewCurrent).toBeFocused();
  await expect(page.getByText('/configuration/input_gain_db')).toBeVisible();
  await expect(save).toBeDisabled();
  await reviewCurrent.press('Enter');
  await expect(enable).not.toBeChecked();
  await expect(page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true })).toHaveValue('2');
  expect(calls).toHaveLength(1);

  await save.press('Enter');
  await expect(page.getByText(/Active revision.*fixture-3/)).toBeVisible();
  expect(calls[1]).toMatchObject({ method: 'PATCH', etag: validator(2),
    body: [{ op: 'replace', path: '/configuration/enabled', value: false }] });
});

test('advertised PUT replaces the public resource even when effective values are unavailable', async ({ page }) => {
  const calls = await installAuthoring(page, { patchAudio: false, effectiveAudioStatus: revision => revision === 1 ? 503 : 404 });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await gain.fill('3.5');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByText(/Active revision.*fixture-2/)).toBeVisible();
  await expect(gain).toHaveValue('3.5');
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).toBeChecked();
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ method: 'PUT', pathname: audioPath, etag: validator(1),
    body: { configuration: { enabled: true, input_gain_db: 3.5 } } });
});

test('accepted Save waits through interrupted storage bookkeeping until confirmed', async ({ page }) => {
  const previous = 'c910e75f-1fe1-4050-bb8c-f550db071695';
  const desired = 'd000745b-db07-45c7-88c4-331f16f5d209';
  const revisions = new RegExp(previous + '|' + desired, 'i');
  let phase = 'accepted';
  const calls = await installAuthoring(page, { receiptRevision: desired, changes: () => ({ status: {
    active_revision: phase === 'accepted' ? previous : desired,
    desired_revision: desired,
    storage: phase === 'confirmed' ? 'ready' : 'interrupted',
    historical_activation: phase === 'confirmed' ? 'confirmed' : 'pending',
  } }) });
  await saveAudioChange(page);

  const notice = page.getByRole('main');
  await expect(notice.getByRole('status')).toHaveCount(0);
  const previousActive = notice.getByText('The controller reports a different active configuration.', { exact: true });
  const waiting = notice.getByText('Activation pending.', { exact: true });
  const active = notice.getByText('The saved settings are active.', { exact: true });
  await expect(notice.getByText('Settings saved.', { exact: true })).toHaveCount(1);
  await expect(previousActive).toBeVisible();
  await expect(waiting).toBeVisible();
  await expect(active).toHaveCount(0);
  await expect(page.locator('body')).not.toContainText(revisions);
  expect(await notice.ariaSnapshot()).not.toMatch(revisions);

  await expect(notice.getByRole('alert')).toHaveCount(0);
  phase = 'activated';
  await expect(active).toBeVisible();
  await expect(waiting).toBeVisible();
  await expect(notice.getByRole('alert')).toHaveCount(0);
  phase = 'confirmed';
  await expect(previousActive).toHaveCount(0);
  await expect(waiting).toHaveCount(0);
  await expect(active).toBeVisible();
  await expect(notice.getByText('Settings saved.', { exact: true })).toHaveCount(1);
  await expect(page.locator('body')).not.toContainText(revisions);
  expect(await notice.ariaSnapshot()).not.toMatch(revisions);
  expect(calls).toHaveLength(1);
});

test('activation shows the last active revision and reports a storage fault after adoption', async ({ page }) => {
  let adopted = false;
  const calls = await installAuthoring(page, { changes: () => ({ status: {
    active_revision: adopted ? 'fixture-2' : 'fixture-1',
    desired_revision: 'fixture-2',
    storage: adopted ? 'storage_fault' : 'ready',
    historical_activation: adopted ? 'recovery_required' : 'pending',
  } }) });
  await saveAudioChange(page);
  await expect(page.getByText(/Desired revision.*fixture-2.*saved/)).toBeVisible();
  await expect(page.getByText(/Active revision.*fixture-1/)).toBeVisible();
  await expect(page.getByText('Activation pending.')).toBeVisible();
  adopted = true;
  await expect(page.getByText(/Active revision.*fixture-2/)).toBeVisible();
  await expect(page.getByRole('alert').getByText('The controller reports an activation or storage problem.')).toBeVisible();
  expect(calls).toHaveLength(1);
});

test('failed activation with ready storage keeps the accepted and active revisions distinct', async ({ page }) => {
  let activation = 'pending';
  const calls = await installAuthoring(page, { changes: () => ({ status: {
    active_revision: activation === 'confirmed' ? 'fixture-2' : 'fixture-1',
    desired_revision: 'fixture-2', storage: 'ready', historical_activation: activation,
  } }) });
  await saveAudioChange(page);
  const pending = page.getByText('Activation pending.', { exact: true });
  await expect(pending).toBeVisible();
  activation = 'failed';
  const problem = page.getByRole('alert').getByText('The controller reports an activation or storage problem.');
  await expect(problem).toBeVisible();
  await expect(pending).toHaveCount(0);
  await expect(page.getByText(/Desired revision.*fixture-2.*saved/)).toBeVisible();
  await expect(page.getByText(/Active revision.*fixture-1/)).toBeVisible();
  activation = 'confirmed';
  await page.getByRole('button', { name: 'Refresh activation status', exact: true }).press('Enter');
  await expect(problem).toHaveCount(0);
  await expect(page.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(calls).toHaveLength(1);
});

test('activation status can be read again after the status link is unavailable', async ({ page }) => {
  let reachable = false;
  const calls = await installAuthoring(page, { changes: () => reachable ? ({ status: {
    active_revision: 'fixture-2', desired_revision: 'fixture-2', storage: 'ready', historical_activation: 'confirmed',
  } }) : null });
  await saveAudioChange(page);
  await expect(page.getByRole('alert').getByText('Activation status is unavailable.')).toBeVisible();
  await expect(page.getByText('Activation pending.')).toHaveCount(0);
  reachable = true;
  await page.getByRole('button', { name: 'Refresh activation status' }).click();
  await expect(page.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(calls).toHaveLength(1);
});

for (const [name, readStatus, path, failure] of [
  ['an accepted write with failed readback can recover without issuing another write', 'audioReadStatus', audioPath, 503],
  ['an accepted site audio write recovers after its effective settings read is denied', 'effectiveAudioStatus', mount + '/effective/site/rx/audio/', 403],
]) test(name, async ({ page }) => {
  let readable = false;
  const calls = await installAuthoring(page, { [readStatus]: revision => revision > 1 && !readable ? failure : null });
  const readResponse = status => page.waitForResponse(response => new URL(response.url()).pathname === path &&
    response.request().method() === 'GET' && response.status() === status);
  const failed = readResponse(failure);
  await saveAudioChange(page);
  expect(await (await failed).json()).toMatchObject({ error: failure === 403 ? 'forbidden' : 'storage_fault' });
  await expect(page.getByText(/Desired revision.*fixture-2.*saved/)).toBeVisible();
  const problem = page.getByRole('alert').getByText('The saved settings could not be read. Refresh them before making another change.');
  await expect(problem).toBeFocused();
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const enabled = page.getByRole('checkbox', { name: 'Enable receive audio' });
  await expect(save).toBeDisabled();
  await expect(enabled).toBeDisabled();

  readable = true;
  const refreshed = readResponse(200);
  const retry = page.getByRole('button', { name: 'Read saved settings' });
  await retry.press('Enter');
  await refreshed;
  await expect(page.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(problem).toHaveCount(0);
  await expect(retry).toHaveCount(0);
  await expect(enabled).toBeEnabled();
  await expect(enabled).not.toBeChecked();
  await expect(save).toBeDisabled();
  expect(calls).toMatchObject([{ method: 'PATCH', pathname: audioPath, etag: validator(1),
    body: [{ op: 'replace', path: '/configuration/enabled', value: false }] }]);
});

test('activation distinguishes the end of polling from a newer desired revision', async ({ page }) => {
  let superseded = false;
  const calls = await installAuthoring(page, { changes: () => ({ status: {
    active_revision: 'fixture-1',
    desired_revision: superseded ? 'fixture-3' : 'fixture-2',
    storage: 'ready',
    historical_activation: superseded ? 'failed' : 'pending',
  } }) });
  await saveAudioChange(page);
  await expect(page.getByText('Activation was still pending when the last check ended.')).toBeVisible({ timeout: 10000 });
  await expect(page.getByText(/Active revision.*fixture-1/)).toBeVisible();
  superseded = true;
  await page.getByRole('button', { name: 'Refresh activation status' }).press('Enter');
  await expect(page.getByText('A newer desired revision was reported.')).toBeVisible();
  await expect(page.getByText('The controller reports an activation or storage problem.')).toHaveCount(0);
  expect(calls).toHaveLength(1);
});

test('a normalized save displays the controller value without replaying the draft', async ({ page }) => {
  const calls = await installAuthoring(page, { normalizeAudio: audio => ({ ...audio, enabled: true }) });
  await saveAudioChange(page);
  await expect(page.getByText('Some settings were normalized or ignored. Review the updated settings.')).toBeVisible();
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).toBeChecked();
  expect(calls).toHaveLength(1);
});

test('create and remove a port through the advertised collection and member', async ({ page }) => {
  const rosterRefresh = Promise.withResolvers();
  let refreshRequested = false;
  const calls = await installAuthoring(page, { beforePortRead: revision => {
    if (revision !== 3) return;
    refreshRequested = true;
    return rosterRefresh.promise;
  } });
  await page.goto('/');
  await page.getByRole('button', { name: 'Add Port', exact: true }).click();
  await page.getByRole('textbox', { name: 'Key', exact: true }).fill('two meters');
  const displayName = page.getByRole('textbox', { name: 'Port display name', exact: true });
  const reason = 'Provide a value for this field.';
  await page.getByRole('button', { name: 'Create member' }).click();
  const summary = page.getByRole('alert');
  await expect(summary).toContainText(reason);
  await expect(displayName).toHaveAttribute('aria-invalid', 'true');
  await expect(displayName).toHaveAccessibleDescription(reason);
  const invalidName = summary.getByRole('link', { name: 'Port display name', exact: true });
  const target = await invalidName.boundingBox();
  expect(target.width).toBeGreaterThanOrEqual(44);
  expect(target.height).toBeGreaterThanOrEqual(44);
  await invalidName.focus();
  await expect(invalidName).toBeInViewport({ ratio: 1 });
  const spokenErrorLink = await summary.evaluate(async element => {
    const { readErrorLink } = await import('/test/browser/reader.js');
    return readErrorLink(element);
  });
  expect(spokenErrorLink).toMatch(/port display name.*link|link.*port display name/i);
  await invalidName.press('Enter');
  await expect(displayName).toBeFocused();
  expect(calls).toHaveLength(0);

  await displayName.fill('Two meter repeater');
  await expect(summary).toHaveCount(0);
  await expect(displayName).not.toHaveAttribute('aria-invalid', 'true');
  await page.getByRole('button', { name: 'Create member' }).click();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
    body: { key: 'two meters', configuration: { name: 'Two meter repeater', inherit_from: 'site' } } }]);
  const port = page.getByRole('group', { name: 'Two meter repeater', exact: true });
  await expect(port).toBeVisible();
  await expect(page.getByRole('button', { name: 'Add Port', exact: true })).toBeFocused();
  await port.getByRole('button', { name: 'Remove', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Remove resource', exact: true }).click();
  expect(calls).toHaveLength(1);
  await page.getByRole('button', { name: 'Confirm resource removal' }).click();
  try {
    await expect.poll(() => refreshRequested).toBe(true);
    await expect(port).toHaveCount(1);
    await expect(page.getByRole('dialog')).toBeVisible();
  } finally {
    rosterRefresh.resolve();
  }
  await expect(port).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Home', level: 1, exact: true })).toBeFocused();
  expect(calls[1]).toMatchObject({ method: 'DELETE', pathname: portPath, etag: '"fixture-2"' });
});

test('the saved port name wraps unbroken text at 320 pixels with enlarged text', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await installAuthoring(page);
  await page.goto('/');
  await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
  await page.getByRole('button', { name: 'Add Port', exact: true }).click();
  await page.getByRole('textbox', { name: 'Key', exact: true }).fill('two meters');
  const name = 'Repeater'.repeat(12);
  await page.getByRole('textbox', { name: 'Port display name', exact: true }).fill(name);
  await page.getByRole('button', { name: 'Create member', exact: true }).click();
  const member = page.getByRole('heading', { name: new RegExp(name + '.*front panel'), level: 2 });
  await expect(member).toBeVisible();
  expect(await member.evaluate(element => ({
    viewport: window.innerWidth,
    pageOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    nameOverflow: element.scrollWidth - element.clientWidth,
  }))).toEqual({ viewport: 320, pageOverflow: 0, nameOverflow: 0 });
});

test('a concurrently removed settings target leaves the rejected draft available for inspection', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, removePortOnInterfaceSave: true });
  await page.goto('/?view=configuration&port=' + portId);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const type = panel.getByRole('combobox', { name: /Value type for.*Clip led pin/ });
  await type.selectOption('string');
  const pin = panel.getByRole('textbox', { name: 'Clip led pin', exact: true });
  await pin.fill('004');
  await panel.getByRole('button', { name: 'Save', exact: true }).click();

  const missing = panel.getByRole('alert').getByText('This resource is no longer available.', { exact: true });
  await expect(missing).toBeFocused();
  await expect(pin).toHaveValue('004');
  await expect(page.getByRole('link', { name: 'Sign out', exact: true })).toBeVisible();
  await expect(page.getByText(/Settings saved\.|Desired revision.*was saved/)).toHaveCount(0);

  await panel.getByRole('button', { name: 'Discard draft', exact: true }).click();
  await expect(missing).toHaveCount(0);
  await expect(type).toHaveValue('null');
  expect(calls).toEqual([{
    method: 'PATCH', pathname: interfacePath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/gpio/clip_led_pin', value: '004' }],
  }]);
});

test('the clip LED can use a numbered or named pin and Reset preserves its binding', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true });
  await page.goto('/?view=configuration&port=' + portId);
  await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const type = page.getByRole('combobox', { name: /Value type for.*Clip led pin/ });
  const numeric = page.getByRole('spinbutton', { name: 'Clip led pin', exact: true });
  const text = page.getByRole('textbox', { name: 'Clip led pin', exact: true });
  const save = async (revision) => {
    expect(calls).toHaveLength(revision - 2);
    await page.getByRole('button', { name: 'Save' }).click();
    await expect(page.getByText(new RegExp('Active revision.*fixture-' + revision))).toBeVisible();
  };
  await expect(type).toHaveValue('null');
  await expect(type.getByRole('option', { name: 'Disabled' })).toBeAttached();
  await type.selectOption('integer');
  await expect(numeric).toHaveValue('0');
  await numeric.fill('4');
  await save(2);

  await type.selectOption('string');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(text).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toHaveLength(1);
  await type.selectOption('null');
  await expect(page.getByRole('alert')).toHaveCount(0);
  await type.selectOption('string');
  await text.fill('004');
  await save(3);

  await type.selectOption('null');
  await expect(text).toHaveCount(0);
  await expect(numeric).toHaveCount(0);
  await save(4);

  await expect(page.getByRole('button', { name: 'Reset to Defaults', exact: true })).toBeDisabled();
  await expect(type).toHaveValue('null');
  expect(calls.map(({ method, pathname, etag, body }) => ({ method, pathname, etag, body }))).toEqual([
    { op: 'replace', value: 4 }, { op: 'replace', value: '004' }, { op: 'replace', value: null },
  ].map((change, index) => ({ method: 'PATCH', pathname: interfacePath, etag: validator(index + 1),
    body: [{ ...change, path: '/configuration/gpio/clip_led_pin' }] })));
});

const accountId = 'f366a54f-92a6-4754-a371-598c009e6722';
const echoPath = portPath + 'protocols/echolink/';
const accountPath = echoPath + accountId + '/';
const credentialsPath = accountPath + 'credentials/';
const statusPath = mount + '/status/ports/' + portId + '/';
const operationsPath = mount + '/operations/';
const bootId = '2452bb78-32d4-484a-937c-787a20c0671b';
const requestPath = operationsPath + bootId + '/';
const credentialSlot = '/configuration/credentials/password';
const fixtureDial = '0015550100';
const fixtureOutgoingCall = '4234893f-26ae-4f44-b908-7725df34e642';

async function installPortManagement(page, syntheticReplacement, {
  dtmf = false, staleCredential = false, phoneAccount = true, outboundPhone = false, rig = false,
} = {}) {
  let revision = 1;
  let ownerGeneration = 3;
  let configured = true;
  const credentials = [];
  const operations = [];
  const credentialReads = [];
  let outgoing = false;
  const paths = {
    '/configuration/ports/{port}/protocols/echolink/{member}/credentials/': {
      get: {}, patch: write('application/json-patch+json'),
    },
    '/operations/{boot}/{request}/': {
      get: {},
      put: {
        parameters: [
          { in: 'header', name: 'If-Match', required: false },
          { in: 'header', name: 'If-None-Match', required: false },
        ],
        requestBody: { content: { 'application/hal+json': { schema: { $ref: schemaPath('operation') } } } },
      },
    },
  };
  const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const linkActions = $defs.linkCommandAction.oneOf.filter(variant => ['connect', 'disconnect'].includes(variant.properties.action.const));
  const phoneActions = $defs.phoneCommandAction.oneOf.filter(({ properties }) =>
    properties.action.const === 'phone_hangup' || (outboundPhone && properties.action.const === 'phone_dial'));
  const phonePath = portPath + 'protocols/phone-patch/';
  const phoneMembers = phoneAccount ? ['2e706903-b83d-4569-8329-6894d95fa9c1'] : [];
  const phoneCall = outboundPhone ? {
    call_id: fixtureOutgoingCall, account: phoneMembers[0], generation: 1,
    direction: 'outgoing', phase: 'attached', attached: true, muted: false, active: true,
  } : { call_id: accountId, active: true };
  const digits = { ...object({ action: { const: 'execute_dtmf' },
    digits: { type: 'string', minLength: 1, maxLength: 4096, pattern: '^[0-9A-D*#]+$' } }),
    required: ['action', 'digits'] };
  const resources = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath),
      describedby: link('openapi.json'), 'rpt:operations': link(operationsPath) } }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths }),
    [sitePath]: () => ({ configuration: { name: 'Fixture station' }, _links: {} }),
    [portsPath]: () => ({ _links: { item: [link(portPath)] } }),
    [portPath]: () => ({ configuration: { name: 'Fixture port' }, id: portId, _links: {
      'rpt:sections': [link(echoPath)], 'rpt:echolink': link(echoPath), 'rpt:status': link(statusPath),
      'rpt:phone-patch': link(phonePath),
      ...(rig && { 'rpt:control': link(portPath + 'control/'), 'rpt:limits': link(portPath + 'limits/') }),
    } }),
    [portPath + 'control/']: () => ({ _links: { 'rpt:effective': link(portPath + 'effective-control/') } }),
    [portPath + 'effective-control/']: () => ({ effective: { enabled: true } }),
    [portPath + 'limits/']: () => ({ _links: { 'rpt:effective': link(portPath + 'effective-limits/') } }),
    [portPath + 'effective-limits/']: () => ({ effective: { modes: ['AM', 'USB'] } }),
    [phonePath]: () => ({ configuration: { members: phoneMembers },
      _links: { item: phoneMembers.map(id => link(phonePath + id + '/')) } }),
    [echoPath]: () => ({ configuration: { members: [accountId] }, _links: { item: [link(accountPath)] } }),
    [accountPath]: () => ({ id: accountId, configuration: {}, _links: {
      'rpt:sections': [link('credentials/')], 'rpt:credentials': link('credentials/'),
    } }),
    [credentialsPath]: () => {
      credentialReads.push(validator(revision));
      return { meta: { credentials: { password_configured: configured }, secrets_state: 'ready' },
        _links: { self: link(credentialsPath), profile: link(profilePath('echolink-credentials')) } };
    },
    [profilePath('echolink-credentials')]: () => ({
      profile: 'echolink-credentials', _links: { describedby: link(schemaPath('echolink-credentials')) },
    }),
    [schemaPath('echolink-credentials')]: () => configuration(object({
      credentials: object({ password: { type: 'string', writeOnly: true } }),
    })),
    [statusPath]: () => ({ status: { active_revision: 'fixture-' + revision, owner_generation: ownerGeneration },
      _links: { 'rpt:peers': link(statusPath + 'peers/'), 'rpt:calls': link(statusPath + 'calls/') } }),
    [statusPath + 'peers/']: () => ({ _embedded: { item: [
      { type: 'echolink', node: '000521', muted: false, active: true },
      { type: 'webrtc', media_binding: bootId, active: true },
    ] } }),
    [statusPath + 'calls/']: () => ({ _embedded: { item: phoneAccount && (!outboundPhone || outgoing)
      ? [phoneCall] : [] } }),
    [operationsPath]: () => ({ boot_id: bootId, _links: {
      'rpt:request': { href: requestPath + '{request}/', templated: true },
    } }),
    [schemaPath('operation')]: () => ({
      ...configuration(object({ submitted: { type: 'boolean' }, action: { oneOf: [
        ...linkActions, ...phoneActions, ...$defs.receiveControlAction.oneOf, ...(dtmf ? [digits] : []), ...(rig ? $defs.radioCommand.oneOf : []),
      ] } })),
      $defs: { actionParameter: $defs.actionParameter },
    }),
    [changesPath]: () => ({ status: { active_revision: 'fixture-' + revision,
      desired_revision: 'fixture-' + revision, historical_activation: 'confirmed' } }),
  };
  const admitted = action => (rig && action.action === 'radio') || action.parameter === '000521' || (dtmf && action.action === 'execute_dtmf')
    || (phoneAccount && action.action === 'rx_mute_toggle' && action.target === 'phone_patch' && action.parameter === undefined)
    || (outboundPhone && phoneAccount && ((action.action === 'phone_dial' && action.parameter === fixtureDial)
      || (action.action === 'phone_hangup' && action.parameter === undefined)));
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      const record = operations.find(entry => entry.path === pathname && admitted(entry.body.action));
      if (outboundPhone && record?.body.action.action === 'phone_dial') outgoing = true;
      if (outboundPhone && record?.body.action.action === 'phone_hangup') outgoing = false;
      const body = record ? {
        _links: { self: link(pathname) },
        receipt: { state: 'completed', outcomes: [
          ...(record.body.action.action === 'execute_dtmf' ? [{ target: bootId, outcome: 'admitted',
            result: { text: 'Other fixture port response' } }] : []),
          { target: portId, outcome: 'admitted',
          result: record.body.action.action === 'execute_dtmf' ? { text: 'Remote reporting enabled' } : { id: bootId },
        }] },
      } : resources[pathname]?.();
      return route.fulfill({ status: body ? 200 : 404, headers: { ETag: validator(revision) }, json: body ?? {} });
    }
    if (method === 'PATCH' && pathname === credentialsPath) {
      const body = request.postDataJSON();
      const [change] = body;
      credentials.push({ etag: request.headers()['if-match'], op: change?.op, path: change?.path,
        count: body.length, replacement: change?.value === syntheticReplacement, cleared: change?.value === '' });
      if (staleCredential && revision === 1) revision++;
      if (request.headers()['if-match'] !== validator(revision)) {
        return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      }
      configured = !!change.value;
      revision++;
      return route.fulfill({ status: 202, json: { desired_revision: 'fixture-' + revision,
        _links: { self: link(pathname), 'rpt:changes': link(changesPath) } } });
    }
    if (method === 'PUT' && pathname.startsWith(requestPath)) {
      const body = request.postDataJSON().configuration;
      operations.push({ path: pathname, create: request.headers()['if-none-match'], body });
      if (!admitted(body.action)) {
        return route.fulfill({ status: 403, json: { error: 'forbidden' } });
      }
      return route.fulfill({ json: { _links: { self: link(pathname) }, receipt: { state: 'submitted', outcomes: [] } } });
    }
    return route.fulfill({ status: 405, json: { error: 'method_not_allowed' } });
  });
  function updateOwner({ revision: activeRevision, generation }) {
    revision = activeRevision;
    ownerGeneration = generation;
  }
  return { credentials, credentialReads, operations, updateOwner };
}

test('credential edits omit, mask, replace and clear while refreshing the validator', async ({ page }) => {
  const synthetic = globalThis.crypto.randomUUID();
  const { credentials, credentialReads } = await installPortManagement(page, synthetic);
  await page.goto('/?view=configuration&port=' + portId);
  await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  await page.getByRole('dialog').getByRole('button', { name: 'Credentials', exact: true }).click();
  await expect(page.getByText('Credential configured', { exact: true })).toBeVisible();
  const save = page.getByRole('button', { name: 'Save' });
  await save.click();
  expect(credentials).toHaveLength(0);
  const choice = page.getByRole('combobox', { name: /Change.*Password/ });
  const password = page.getByLabel('Password', { exact: true });
  await choice.selectOption('replace');
  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).toHaveAttribute('autocomplete', 'new-password');
  await password.fill(synthetic);
  expect((await page.getByRole('dialog').textContent()).includes(synthetic)).toBe(false);
  await page.getByRole('button', { name: 'Discard draft' }).click();
  await expect(password).toHaveCount(0);
  expect(credentials).toHaveLength(0);
  await choice.selectOption('replace');
  await password.fill(synthetic);
  await save.click();
  await expect(page.getByText(/Desired revision.*fixture-2/)).toBeVisible();
  await expect.poll(() => credentialReads).toContain('"fixture-2"');
  await expect(password).toHaveCount(0);
  await choice.selectOption('clear');
  await save.click();
  await expect(page.getByText('Credential unconfigured', { exact: true })).toBeVisible();
  expect(credentials).toEqual([
    { etag: '"fixture-1"', op: 'replace', path: credentialSlot, count: 1, replacement: true, cleared: false },
    { etag: '"fixture-2"', op: 'replace', path: credentialSlot, count: 1, replacement: false, cleared: true },
  ]);
});

test('a stale credential save requires a fresh deliberate password replacement', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { credentials, credentialReads } = await installPortManagement(page, replacement, { staleCredential: true });
  await page.goto('/?view=configuration&port=' + portId);
  await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  await page.getByRole('dialog').getByRole('button', { name: 'Credentials', exact: true }).click();

  const choice = page.getByRole('combobox', { name: /Change.*Password/ });
  const password = page.getByLabel('Password', { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await choice.selectOption('replace');
  await password.fill(globalThis.crypto.randomUUID());
  await save.click();

  await expect(page.getByRole('alert')).toContainText('The configuration changed after you opened this draft.');
  await expect(choice).toHaveValue('omit');
  await expect(password).toHaveCount(0);
  await expect(page.getByText(/Desired revision.*was saved/)).toHaveCount(0);
  const compare = page.getByRole('button', { name: 'Review draft against current values', exact: true });
  await expect(compare).toBeEnabled();
  await compare.press('Enter');
  await expect(page.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  expect(credentialReads).toContain(validator(2));
  expect(credentials).toHaveLength(1);

  await choice.selectOption('replace');
  await password.fill(replacement);
  expect(credentials).toHaveLength(1);
  await save.click();
  await expect(page.getByText(/Desired revision.*fixture-3/)).toBeVisible();
  expect(credentials).toEqual([
    { etag: validator(1), op: 'replace', path: credentialSlot, count: 1, replacement: false, cleared: false },
    { etag: validator(2), op: 'replace', path: credentialSlot, count: 1, replacement: true, cleared: false },
  ]);
});

async function hashCredentials(page, replacement, kind = 'mailbox') {
  const id = '35007ba8-a4c1-4dd3-8474-1ab091dd8d1c';
  const collection = sitePath + 'mailboxes/';
  const mailbox = collection + id + '/';
  const command = kind === 'command';
  const resource = command ? sitePath + 'command/settings/' : mailbox;
  const section = command ? resource : collection;
  const routePath = command ? '/configuration/site/command/settings/credentials/' : '/configuration/site/mailboxes/{member}/credentials/';
  const flags = command ? { lock_configured: true, unlock_configured: true } : { pin_configured: true };
  const target = resource + 'credentials/';
  const profile = profilePath(kind + '-credentials');
  const schema = schemaPath(kind + '-credentials');
  const openapi = mount + '/openapi.json';
  const hash = { type: 'string', writeOnly: true };
  const calls = [];
  let revision = 1;
  await installFixture(page, { resources: {
    [mount + '/']: { _links: { 'rpt:site': link(sitePath), describedby: link(openapi) } },
    [sitePath]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:sections': [link(section)], [command ? 'rpt:command' : 'rpt:mailboxes']: link(section),
    } },
    [collection]: { configuration: { members: [id] }, _links: { item: [link(mailbox)] } },
    [resource]: { ...(command ? { configuration: { muting: false } }
      : { id, key: '5712', configuration: { callsign: 'N0CALL' } }), _links: {
      'rpt:sections': [link('credentials/')], 'rpt:credentials': link('credentials/'),
    } },
    [profile]: { profile: kind + '-credentials', _links: { describedby: link(schema) } },
    [schema]: configuration(object(command ? { admin: object({ lock_hash: hash, unlock_hash: hash }) } : { pin_hash: hash })),
    [openapi]: { servers: [{ url: mount }], paths: {
      [routePath]: { get: {}, patch: write('application/json-patch+json') },
    } },
  } });
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const [change, ...extra] = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], op: change?.op, path: change?.path,
        replacementMatched: change?.value === replacement, extra: extra.length });
      revision++;
      return route.fulfill({ status: 202, json: { desired_revision: 'fixture-' + revision } });
    }
    return route.fulfill({ headers: { ETag: validator(revision) }, json: {
      meta: { credentials: flags, secrets_state: 'ready' },
      _links: { self: link(target), profile: link(profile) },
    } });
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Messages & Automation', command ? 'DTMF and commands' : 'Mailboxes');
  if (command) await openNavigationPage(page, 'Messages & Automation', 'DTMF and commands', 'Credentials');
  else {
    await page.getByRole('button', { name: /^Edit.*N0CALL/ }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Credentials', exact: true }).click();
  }
  return calls;
}

test('DTMF lock credential rejects a truncated PHC output before saving', async ({ page }) => {
  // Public shape-only bytes, independent of any DTMF code.
  const prefix = '$argon2id$v=19$m=8192,t=2,p=1$' + btoa('example-test-salt').replace(/=+$/, '') + '$';
  const replacement = prefix + btoa('x'.repeat(32)).replace(/=+$/, '');
  const calls = await hashCredentials(page, replacement, 'command');
  const name = 'DTMF lock credential hash';
  await page.getByRole('combobox', { name: /Change.*DTMF lock credential hash/ }).selectOption('replace');
  const input = page.getByLabel(name, { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(input).toHaveAttribute('type', 'password');
  await input.fill(prefix + 'A');
  await save.click();
  const feedback = page.getByRole('alert');
  await feedback.getByRole('link', { name, exact: true }).press('Enter');
  await expect(input).toBeFocused();
  await expect(input).toHaveAccessibleDescription(/DTMF administration credential.*Enter a valid replacement/);
  expect(calls).toHaveLength(0);
  await input.fill(replacement);
  await expect(feedback).toHaveCount(0);
  await save.click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: validator(1), op: 'replace', path: '/configuration/admin/lock_hash',
    replacementMatched: true, extra: 0 }]);
  await expect(input).toHaveCount(0);
});

test('mailbox hash validation retains the masked edit and blocks invalid saves', async ({ page }) => {
  // Public shape-only bytes. No PIN or derived credential is used in this fixture.
  const encoded = size => btoa('x'.repeat(size)).replace(/=+$/, '');
  const replacement = `$argon2id$v=19$m=19456,t=2,p=1$${encoded(16)}$${encoded(32)}`;
  const malformed = replacement.replace('m=19456', 'm=1024');
  const calls = await hashCredentials(page, replacement);
  const choice = page.getByRole('combobox', { name: /Change.*Mailbox PIN hash/ });
  const hash = page.getByLabel('Mailbox PIN hash', { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const feedback = page.getByRole('alert');
  const error = /Paste an Argon2id PHC encoded hash.*Enter a valid replacement password or encoded credential hash/;
  await expect(page.getByText('Credential configured', { exact: true })).toBeVisible();
  await choice.selectOption('replace');
  await expect(hash).toHaveAttribute('type', 'password');
  await hash.fill(malformed);
  await save.click();
  await expect(hash).toHaveAccessibleDescription(error);
  await expect(hash).toHaveAttribute('aria-invalid', 'true');
  await feedback.getByRole('link', { name: 'Mailbox PIN hash', exact: true }).press('Enter');
  await expect(hash).toBeFocused();
  expect(await hash.evaluate((field, expected) => field.value === expected, malformed)).toBe(true);
  expect((await page.locator('main').textContent()).includes(malformed)).toBe(false);
  await expect(save).toBeEnabled();
  expect(calls).toHaveLength(0);

  await hash.fill(replacement);
  await expect(feedback).toHaveCount(0);
  await hash.evaluate((field, invalid) => { field.value = invalid; }, malformed);
  await save.click();
  await expect(hash).toHaveAccessibleDescription(error);
  await expect(save).toBeEnabled();
  expect(calls).toHaveLength(0);
  await choice.selectOption('omit');
  await expect(hash).toHaveCount(0);
  await expect(feedback).toHaveCount(0);
  await choice.selectOption('replace');
  await hash.fill(replacement);
  expect((await page.locator('main').textContent()).includes(replacement)).toBe(false);
  expect(calls).toHaveLength(0);
  await save.click();
  await expect.poll(() => calls.length).toBe(1);
  expect(calls).toEqual([{ etag: '"fixture-1"', op: 'replace', path: '/configuration/pin_hash',
    replacementMatched: true, extra: 0 }]);
  await expect(hash).toHaveCount(0);
});

test('live connection actions preserve the typed target and follow the receipt', async ({ page }) => {
  const { operations } = await installPortManagement(page);
  await page.goto('/?view=connections&port=' + portId);
  for (const [caption, header] of [
    ['000521', 'Peer detail'], ['Unnamed peer', 'Peer detail'], ['Unnamed call', 'Call detail'],
  ]) {
    const table = page.getByRole('table', { name: caption, exact: true });
    await expect(table.getByRole('columnheader')).toHaveText([header, 'Value']);
    await expect(table.getByRole('rowheader', { name: 'Active', exact: true })).toBeVisible();
  }
  await expect(page.getByRole('main')).not.toContainText(bootId);
  await expect(page.getByRole('main')).not.toContainText(accountId);
  await page.getByRole('combobox', { name: 'Action', exact: true }).selectOption('connect');
  const mode = page.getByRole('combobox', { name: 'Operating mode', exact: true });
  await expect(mode.locator('option:checked')).toHaveText('Receive and transmit');
  await mode.selectOption({ label: 'Monitor' });
  const parameter = page.getByRole('textbox', { name: 'Parameter', exact: true });
  await parameter.fill('000521');
  const review = page.getByRole('button', { name: 'Review action', exact: true });
  const submit = page.getByRole('button', { name: 'Submit action', exact: true });
  const cancel = page.getByRole('button', { name: 'Cancel', exact: true });
  await review.press('Enter');
  await expect(submit).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(cancel).toBeFocused();
  await page.keyboard.press('Space');
  await expect(review).toBeFocused();
  await expect(submit).toHaveCount(0);
  await expect(parameter).toHaveValue('000521');
  await expect(mode.locator('option:checked')).toHaveText('Monitor');
  expect(operations).toHaveLength(0);

  await page.keyboard.press('Enter');
  await expect(submit).toBeFocused();
  expect(operations).toHaveLength(0);
  await page.keyboard.press('Enter');
  await expect(page.getByText(/Operation state.*Submitted/)).toBeVisible();
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  await expect(review).toBeFocused();
  await expect(page.getByRole('status').filter({ hasText: /Operation state.*Completed/ })).toHaveCount(0);
  await expect(page.getByRole('main')).not.toContainText(bootId);
  expect(operations).toHaveLength(1);
  expect(operations[0]).toMatchObject({
    create: '*',
    body: { submitted: true, action: { action: 'connect', mode: 'monitor', parameter: '000521' },
      targets: [portId], expected_active_revision: 'fixture-1' },
  });
  expect(operations[0].path.slice(requestPath.length)).toMatch(/^[0-9a-f-]{36}\/$/);
  await parameter.fill('000522');
  await review.press('Enter');
  await expect(submit).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('alert').getByText('The controller denied this request.', { exact: true })).toBeFocused();
  await expect(page.getByText(/Operation state.*Completed/)).toHaveCount(0);
  expect(operations).toHaveLength(2);
});

test('disconnecting a direct peer requires review of the current port owner', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page, undefined, { phoneAccount: false });
  await page.goto('/?view=connections&port=' + portId);
  await expect(page.getByRole('table', { name: '000521', exact: true })).toBeVisible();
  const action = page.getByRole('combobox', { name: 'Action', exact: true });
  await action.selectOption('disconnect');
  await expect(action.locator('option[value="phone_hangup"]')).toHaveCount(0);
  const parameter = page.getByRole('textbox', { name: 'Parameter', exact: true });
  await parameter.fill('000521');
  const review = page.getByRole('button', { name: 'Review action', exact: true });
  const submit = page.getByRole('button', { name: 'Submit action', exact: true });
  await review.press('Enter');
  await expect(submit).toBeFocused();
  updateOwner({ revision: 1, generation: 4 });
  await submit.press('Enter');
  await expect(page.getByRole('alert')).toContainText('the active configuration changed');
  await expect(parameter).toHaveValue('000521');
  expect(operations).toHaveLength(0);

  await review.press('Enter');
  await expect(submit).toBeFocused();
  expect(operations).toHaveLength(0);
  await submit.press('Enter');
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  expect(operations).toEqual([{
    path: expect.stringMatching(new RegExp('^' + requestPath + '[0-9a-f-]{36}/$')),
    create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'disconnect', parameter: '000521' } },
  }]);
});

test('refreshing connections updates peer and call tables while preserving a reviewed action', async ({ page }) => {
  const { operations } = await installPortManagement(page);
  const writes = [];
  page.on('request', request => {
    if (new URL(request.url()).pathname.startsWith(mount + '/') &&
        ['POST', 'PUT', 'PATCH', 'DELETE'].includes(request.method())) writes.push(request.method());
  });
  await page.goto('/?view=connections&port=' + portId);
  const table = name => page.getByRole('table', { name, exact: true });
  const button = name => page.getByRole('button', { name, exact: true });
  await expect(table('000521')).toBeVisible();
  await expect(table('Unnamed call')).toBeVisible();
  const action = page.getByRole('combobox', { name: 'Action', exact: true });
  await action.selectOption('connect');
  const mode = page.getByRole('combobox', { name: 'Operating mode', exact: true });
  await mode.selectOption({ label: 'Monitor' });
  const parameter = page.getByRole('textbox', { name: 'Parameter', exact: true });
  await parameter.fill('000521');
  await button('Review action').press('Enter');
  const submit = button('Submit action');
  await expect(submit).toBeFocused();

  // The original peer and caller have left, and another peer has connected.
  for (const [collection, item] of Object.entries({
    peers: [{ type: 'echolink', node: '000522', active: true }], calls: [],
  })) {
    await page.route('**' + statusPath + collection + '/', route => route.fulfill({ json: { _embedded: { item } } }));
  }
  const refresh = button('Refresh connections');
  await refresh.press('Enter');
  await expect(table('000522')).toBeVisible();
  await expect(table('000521')).toHaveCount(0);
  await expect(table('Unnamed call')).toHaveCount(0);
  await expect(page.getByText('No current connections.', { exact: true })).toBeVisible();
  await expect(refresh).toBeFocused();
  await expect(action).toHaveValue('connect');
  await expect(mode.locator('option:checked')).toHaveText('Monitor');
  await expect(parameter).toHaveValue('000521');
  await expect(submit).toBeEnabled();
  expect(writes).toEqual([]);

  const settle = Promise.withResolvers();
  await page.route(url => url.pathname.startsWith(requestPath), async route => {
    if (route.request().method() === 'GET') await settle.promise;
    return route.fallback();
  });
  try {
    await submit.press('Enter');
    await expect(page.getByText(/Operation state.*Submitted/)).toBeVisible();
    await refresh.focus();
  } finally {
    settle.resolve();
  }
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  await expect(refresh).toBeFocused();
  expect(writes).toEqual(['PUT']);
  expect(operations).toHaveLength(1);
  expect(operations[0].body).toEqual({
    submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
    action: { action: 'connect', mode: 'monitor', parameter: '000521' },
  });
});

for (const phoneAccount of [false, true]) {
  test(`receive mute offers and submits the reviewed target ${phoneAccount ? 'with' : 'without'} a phone account`, async ({ page }) => {
    const { operations } = await installPortManagement(page, undefined, { phoneAccount });
    await page.goto('/?view=connections&port=' + portId);
    await page.getByRole('combobox', { name: 'Action', exact: true }).selectOption('rx_mute_toggle');
    const variants = page.getByRole('combobox', { name: 'Action options', exact: true });
    await expect(variants.locator('option')).toHaveText(phoneAccount
      ? ['Port', 'Peer', 'Peers', 'Phone patch'] : ['Port', 'Peer', 'Peers']);
    await variants.selectOption({ label: 'Peer' });
    const parameter = page.getByRole('textbox', { name: 'Parameter', exact: true });
    await parameter.fill('000521');
    const review = page.getByRole('button', { name: 'Review action', exact: true });
    const submit = page.getByRole('button', { name: 'Submit action', exact: true });
    await review.press('Enter');
    await expect(submit).toBeVisible();
    if (phoneAccount) {
      await variants.selectOption({ label: 'Phone patch' });
      await expect(parameter).toHaveValue('');
      await expect(submit).toHaveCount(0);
      await review.press('Enter');
      await expect(submit).toBeVisible();
    }
    expect(operations).toHaveLength(0);
    await submit.press('Enter');
    await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
    expect(operations).toHaveLength(1);
    expect(operations[0].create).toBe('*');
    expect(operations[0].body).toEqual({
      submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: phoneAccount ? { action: 'rx_mute_toggle', target: 'phone_patch' }
        : { action: 'rx_mute_toggle', target: 'peer', parameter: '000521' },
    });
  });
}

test('Connections dials and hangs up through advertised PhonePatch actions', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { outboundPhone: true });
  await page.goto('/?view=connections&port=' + portId);

  const main = page.getByRole('main');
  const action = main.getByRole('combobox', { name: 'Action', exact: true });
  const parameter = main.getByRole('textbox', { name: 'Parameter', exact: true });
  const review = main.getByRole('button', { name: 'Review action', exact: true });
  const submit = main.getByRole('button', { name: 'Submit action', exact: true });
  const completed = main.getByText(/Operation state.*Completed/);
  const call = main.getByRole('table', { name: 'Unnamed call', exact: true });
  await expect(call).toHaveCount(0);
  await action.selectOption('phone_dial');
  await parameter.fill(fixtureDial);
  await review.press('Enter');
  await expect(submit).toBeFocused();
  expect(operations).toHaveLength(0);
  await submit.press('Enter');
  await expect(completed).toBeVisible();
  await expect(call).toBeVisible();
  await expect(call.getByRole('cell', { name: 'Outgoing', exact: true })).toBeVisible();

  await action.selectOption('phone_hangup');
  await expect(parameter).toHaveCount(0);
  await review.press('Enter');
  await expect(submit).toBeFocused();
  expect(operations).toHaveLength(1);
  await submit.press('Enter');
  await expect(call).toHaveCount(0);
  await expect(completed).toBeVisible();
  expect(operations.map(({ create, body }) => ({ create, body }))).toEqual([
    { create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'phone_dial', parameter: fixtureDial } } },
    { create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'phone_hangup' } } },
  ]);
  expect(operations[0].path).not.toEqual(operations[1].path);
  await expect(main).not.toContainText(fixtureOutgoingCall);
});

test('live actions require a new review when the active revision or owner changes', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page);
  await page.goto('/?view=connections&port=' + portId);
  await page.getByRole('combobox', { name: 'Action', exact: true }).selectOption('connect');
  const parameter = page.getByRole('textbox', { name: 'Parameter', exact: true });
  await parameter.fill('000521');
  const review = page.getByRole('button', { name: 'Review action', exact: true });
  const submit = page.getByRole('button', { name: 'Submit action', exact: true });
  const conflict = page.getByRole('alert');
  for (const change of [{ revision: 2, generation: 3 }, { revision: 2, generation: 4 }]) {
    await review.press('Enter');
    await expect(submit).toBeFocused();
    updateOwner(change);
    await submit.press('Enter');
    await expect(conflict).toContainText('the active configuration changed');
    await expect(parameter).toHaveValue('000521');
    expect(operations).toHaveLength(0);
    await expect(review).toBeVisible();
  }

  await review.press('Enter');
  expect(operations).toHaveLength(0);
  await submit.press('Enter');
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  expect(operations).toHaveLength(1);
  expect(operations[0].body).toEqual({
    submitted: true, action: { action: 'connect', mode: 'transceive', parameter: '000521' },
    targets: [portId], expected_active_revision: 'fixture-2',
  });
});


test('Radio sends one exact DTMF operation on Enter or Send', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { dtmf: true });
  const sequence = '*806#*355553#';
  await page.goto('/?port=' + portId);
  const main = page.getByRole('main');
  await expect(page.getByRole('contentinfo')).toHaveCount(0);
  for (const name of ['Front panel', 'Radio connection', 'DTMF']) {
    await expect(main.getByRole('region', { name, exact: true })).toBeVisible();
  }
  const digits = main.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  const send = main.getByRole('button', { name: 'Send DTMF', exact: true });
  await digits.fill('*806#,bad');
  await send.click();
  expect(await digits.evaluate(input => input.validity.valid)).toBe(false);
  expect(operations).toHaveLength(0);
  const submissions = [() => digits.press('Enter'), () => send.click()];
  for (const [index, submit] of submissions.entries()) {
    await digits.fill(sequence);
    await submit();
    await expect.poll(() => operations.length).toBe(index + 1);
    await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
    await expect(main.getByText('Remote reporting enabled', { exact: true })).toBeVisible();
    await expect(main.getByText('Other fixture port response')).toHaveCount(0);
    await expect(digits).toHaveValue('');
    expect((await main.textContent()).includes(sequence)).toBe(false);
  }
  expect(operations.map(({ path, create, body }) => ({ create, body, href: path.slice(requestPath.length) })))
    .toEqual([0, 1].map(() => ({
      create: '*',
      body: { submitted: true, action: { action: 'execute_dtmf', digits: sequence },
        targets: [portId], expected_active_revision: 'fixture-1' },
      href: expect.stringMatching(/^[0-9a-f-]{36}\/$/),
    })));
  expect(operations[0].path).not.toBe(operations[1].path);
});

test('Radio keeps unsent DTMF when the active owner changed', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page, undefined, { dtmf: true });
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  await digits.fill('*806#');
  updateOwner({ revision: 2, generation: 4 });
  await digits.press('Enter');
  await expect(page.getByRole('alert')).toContainText('the active configuration changed');
  await expect(digits).toHaveValue('*806#');
  expect(operations).toHaveLength(0);

  await digits.press('Enter');
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  await expect(digits).toHaveValue('');
  expect(operations).toHaveLength(1);
  expect(operations[0].body.action.digits).toBe('*806#');
  expect(operations[0].body.expected_active_revision).toBe('fixture-2');
});

test('Radio sends the first DTMF command using the newly loaded port descriptor', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page, undefined, { dtmf: true });
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  const completed = page.getByText(/Operation state.*Completed/);
  await digits.fill('*70#');
  await digits.press('Enter');
  await expect(completed).toBeVisible();
  expect(operations.map(write => write.body.expected_active_revision)).toEqual(['fixture-1']);

  updateOwner({ revision: 2, generation: 4 });
  const descriptor = page.waitForResponse(response => new URL(response.url()).pathname === portStatusPath);
  const controls = page.waitForResponse(response => new URL(response.url()).pathname === schemaPath('operation'));
  await page.getByRole('button', { name: 'Diagnostics', exact: true }).press('Enter');
  await descriptor;
  await controls;
  await expect(digits).toBeVisible();

  await digits.fill('*70#');
  await digits.press('Enter');
  await expect.poll(() => operations.map(write => write.body.expected_active_revision))
    .toEqual(['fixture-1', 'fixture-2']);
  await expect(completed).toBeVisible();
  await expect(page.getByRole('alert').filter({ hasText: /active configuration changed/ })).toHaveCount(0);
  expect(new URL(page.url()).searchParams.get('port')).toBe(portId);
});

test('Radio omits DTMF when the operation profile does not advertise it', async ({ page }) => {
  const { operations } = await installPortManagement(page);
  const discovery = page.waitForResponse(response => new URL(response.url()).pathname === schemaPath('operation'));
  await page.goto('/?port=' + portId);
  await discovery;
  await expect(page.getByRole('textbox', { name: 'DTMF sequence', exact: true })).toHaveCount(0);
  expect(operations).toHaveLength(0);
});

test('Radio suppresses repeated DTMF submissions while an operation is pending', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { dtmf: true });
  const pendingRead = Promise.withResolvers();
  await page.route(url => url.pathname.startsWith(requestPath), route =>
    route.request().method() === 'GET' ? pendingRead.promise.then(() => route.fallback()) : route.fallback());
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  const send = page.getByRole('button', { name: 'Send DTMF', exact: true });
  const sequence = '*806#*355553#';
  try {
    await digits.fill(sequence);
    await digits.press('Enter');
    await expect(page.getByText(/Operation state.*Submitted/)).toBeVisible();
    await expect(send).toHaveAttribute('aria-disabled', 'true');
    await expect(digits).toHaveAttribute('readonly', '');
    await expect(digits).toHaveValue('');
    await digits.press('Enter');
    await send.press('Space');
    expect(operations).toHaveLength(1);
  } finally {
    pendingRead.resolve();
  }
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  await expect(send).toHaveAttribute('aria-disabled', 'false');
  await expect(page.getByRole('status').filter({ hasText: /Operation state/ })).toHaveCount(0);
  expect(operations).toHaveLength(1);
  expect(operations[0].body.action).toEqual({ action: 'execute_dtmf', digits: sequence });
  await expect(page.getByRole('main')).not.toContainText(sequence);
});

test('Radio announces a rejected DTMF receipt without revealing the submitted sequence', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { dtmf: true });
  await page.route(url => url.pathname.startsWith(requestPath), route =>
    route.request().method() === 'GET' ? route.fulfill({
      json: { receipt: { state: 'rejected', outcomes: [{ target: portId, outcome: 'rejected',
        result: { digits: operations[0].body.action.digits } }] } },
    }) : route.fallback());
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  const sequence = '*806#';
  await digits.fill(sequence);
  await digits.press('Enter');
  await expect(page.getByRole('alert').filter({ hasText: /Operation state.*Rejected/ })).toBeVisible();
  await expect(digits).toHaveValue('');
  await expect(page.getByRole('main')).not.toContainText(sequence);
  expect(operations).toHaveLength(1);
});

test('a configured remote base uses reviewed frequency, offset and permitted modes for its own port', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { rig: true });
  await page.goto('/?port=' + portId);
  await page.getByRole('spinbutton', { name: 'Frequency (MHz)' }).fill('145.575');
  await page.getByRole('combobox', { name: 'Offset direction' }).selectOption('minus');
  await page.getByRole('button', { name: 'Set frequency and offset' }).click();
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  const mode = page.getByRole('combobox', { name: 'Operating mode' });
  await expect(mode.locator('option')).toHaveText(['AM', 'USB']);
  await mode.selectOption('USB');
  await page.getByRole('button', { name: 'Set mode' }).press('Enter');
  await expect.poll(() => operations.length).toBe(2);
  expect(operations.map(row => row.body)).toEqual([
    { action: { action: 'radio', operation: 'set_frequency', frequency_mhz: 145.575, offset_direction: 'minus' },
      submitted: true, targets: [portId], expected_active_revision: 'fixture-1' },
    { action: { action: 'radio', operation: 'set_mode', selector: 3 },
      submitted: true, targets: [portId], expected_active_revision: 'fixture-1' },
  ]);
});
