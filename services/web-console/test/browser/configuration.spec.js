import { Buffer } from 'node:buffer';
import { readFileSync } from 'node:fs';
import AxeBuilder from '@axe-core/playwright';
import { expect, test } from './runner.js';
import { homeHeading, accountMenu, chooseAccountAction, homeActionName, installFixture, openConfigurationTask, openHomePortActions, openNavigationPage, openPortConfiguration, selectPortSetting } from './fixture.js';

const mount = '/api/v1';
const sitePath = mount + '/configuration/site/';
const radioPath = sitePath + 'radio/';
const telemetryPath = sitePath + 'telemetry/settings/';
const speechVoicesPath = mount + '/speech/voices/';
const audioPath = sitePath + 'rx/audio/';
const portsPath = mount + '/configuration/ports/';
const commissioningPath = mount + '/commissioning/';
const portId = '23c18c72-3313-453c-a51b-c1ff0591cdb7';
const portPath = portsPath + portId + '/';
const portRadioPath = portPath + 'radio/';
const interfacePath = portPath + 'interface/';
const interfacePreviewPath = interfacePath + 'preview/';
const effectiveInterface = interfacePath.replace('/configuration/', '/effective/');
const txAudioPath = portPath + 'tx/audio/';
const siteTxAudioPath = sitePath + 'tx/audio/';
const effectivePath = path => path.replace('/configuration/', '/effective/');
const effectiveSite = sitePath.replace('/configuration/', '/effective/');
const effectivePort = portPath.replace('/configuration/', '/effective/');
const portStatusPath = mount + '/status/ports/' + portId + '/';
const protocolsPath = portPath + 'protocols/';
const setupAccountId = '58b02f16-b1f5-419f-8abb-4ad3a96f1563';
const replacementSetupAccountId = 'f946b3fe-46f8-4e09-9cf5-1cdf694a34a4';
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

const publishedFactoryProfiles = ['simplex', 'repeater', 'sa818-simplex', 'usb-simplex', 'usb-repeater'];

async function installAuthoring(page, { stale = false, changes, audioReadStatus, effectiveAudioStatus, patchAudio = true, staleAudioProjection,
  normalizeAudio = value => value, configuredPort = false, beforePortRead, denyAudioWrite = false, generalRadio = false, changeRadioAfterSiteWrite = false,
  uncertainAudioWrite = false, beforeAudioReceipt, audioNoContent = false, receiptRevision, portReceiptLocation,
  removePortOnInterfaceSave = false, interfaceTxAssignments = false, interfacePreview = false, generalTelemetry = false, interfaceGains,
  speechVoices, discoverSpeechVoices = true, uploadSpeechModels = false, multiport, factoryProfiles, factoryRadio, commissioning,
  setupServices = [], uncertainSetupService, malformedSetupService, deniedSetupService, replaceSetupService,
  beforeServiceRead, serviceCollection, serviceSchema, serviceReceipt, serviceWriteStatus, serviceRegistration,
  serviceCreateLocation, serviceWritable = true } = {}) {
  const calls = [];
  let revision = 1;
  const site = { name: 'Fixture station', ...(multiport != null && { multiport }) };
  const enabled = { type: 'boolean', default: true };
  function patchMetadata(metadata, changes) {
    for (const { op, path, value } of changes) {
      const key = path.split('/').at(-1);
      if (op === 'remove') delete metadata[key];
      else metadata[key] = key === 'name' ? value.replace(/\s+/g, ' ') : value;
    }
  }
  let audio = { enabled: true, input_gain_db: 1 };
  let duplex = 'half';
  let telemetry = { duck_db: -20, ...(speechVoices && { speech: {
    voice: speechVoices.find(voice => voice.ready)?.model, timing: { speed: 'medium' }, level_db: 0,
  } }) };
  let gpio = { clip_led_pin: null };
  const hardwareAudio = interfaceGains ?? { input_gain_db: 3, output_a_gain_db: -2, output_b_gain_db: 1 };
  const txAudio = {
    output_a_assignment: 'composite', output_b_assignment: 'tone',
    preemphasis: { enabled: true, corner_hz: 300 },
  };
  let port = configuredPort ? { key: 'fixture-port', configuration: { name: 'Fixture port', inherit_from: 'site' } } : null;
  const portBody = configuration({
    ...object({ name: { type: 'string', minLength: 1 }, enabled, inherit_from: { const: 'site' } }),
    required: ['name', 'inherit_from'],
  });
  const portCreateBody = configuration({
    ...portBody.properties.configuration,
    properties: { callsign: { type: 'string' }, ...portBody.properties.configuration.properties, language: { type: 'string', default: 'en-US' }, ...(factoryProfiles && {
      factory_profile: { type: 'string', enum: factoryProfiles, default: 'simplex' },
    }) },
  });
  const schemas = {
    site: configuration({ ...object({
      name: { type: 'string', minLength: 1 }, enabled,
      ...(multiport != null && { multiport: { type: 'boolean' } }),
    }), required: ['name'] }),
    'rx-audio': configuration(object({
      enabled: { type: 'boolean' },
      input_gain_db: { type: 'number', minimum: -20, maximum: 20 },
    })),
    'port-collection': configuration(object({ members: { type: 'array', items: { type: 'string', format: 'uuid' } } })),
    'port-collection-create': { ...portCreateBody, properties: { ...portCreateBody.properties, key: { type: 'string', minLength: 1 } },
      required: ['key', 'configuration'] },
    port: portBody,
  };
  const media = 'application/hal+json';
  const paths = {
    '/configuration/site/': { get: {}, patch: write('application/json-patch+json') },
    ...(commissioning && { '/commissioning/': { get: {}, post: write(media) } }),
    '/configuration/site/radio/': { get: {}, patch: write('application/json-patch+json') },
    ...(generalTelemetry && {
      '/configuration/site/telemetry/settings/': { get: {}, patch: write('application/json-patch+json') },
    }),
    ...(speechVoices && {
      '/speech/voices/': { get: {}, ...(uploadSpeechModels && { post: {
        requestBody: { content: { [media]: { schema: { type: 'object' } } } },
      } }) },
      ...(uploadSpeechModels && { '/speech/voices/{member}/': {
        get: {}, patch: write('application/json-patch+json'), delete: write(),
      } }),
    }),
    '/configuration/site/rx/audio/': { get: {}, put: write(media, 'rx-audio'),
      ...(patchAudio && { patch: write('application/json-patch+json') }),
    },
    '/configuration/ports/{port}/radio/': { get: {}, patch: write('application/json-patch+json') },
    '/configuration/ports/{port}/interface/': { get: {}, patch: write('application/json-patch+json') },
    ...(interfacePreview && {
      '/configuration/ports/{port}/interface/preview/{id}/': {
        put: { parameters: ['If-Match', 'If-None-Match'].map(name => ({ in: 'header', name, required: false })),
          requestBody: { content: { [media]: {} } } },
        delete: write(),
      },
    }),
    ...(interfaceTxAssignments && {
      '/configuration/ports/{port}/tx/audio/': { get: {}, patch: write('application/json-patch+json') },
    }),
    '/configuration/ports/': { get: {}, post: write(media, 'port-collection-create') },
    '/configuration/ports/{port}/': { get: {}, patch: write('application/json-patch+json'), delete: write() },
  };
  function receipt(self, up) {
    return { desired_revision: receiptRevision ?? 'fixture-' + revision,
      _links: { self: link(self), up: link(up), 'rpt:changes': link(changesPath) } };
  }
  const metadata = () => ({ configuration_revision: 'fixture-' + revision });
  const resources = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), 'rpt:health': link(mount + '/health/'), describedby: link('openapi.json'),
      ...(commissioning && { 'rpt:commissioning': link(commissioningPath) }),
      ...(speechVoices && discoverSpeechVoices && { 'rpt:speech-voices': link(speechVoicesPath) }),
    } }),
    [commissioningPath]: () => commissioning && ({ interfaces: [], _links: { self: link(commissioningPath) } }),
    ...(speechVoices && {
      [speechVoicesPath]: () => ({ upload_supported: false,
        _embedded: { item: speechVoices }, _links: { self: link(speechVoicesPath) } }),
    }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths }),
    [sitePath]: () => ({ configuration: site, meta: metadata(), _links: {
      self: link(sitePath), profile: link(profilePath('site')), 'rpt:sections': [link('rx/audio/'), link('interface/')],
      ...(generalRadio && { 'rpt:radio': link(radioPath) }),
      ...(generalTelemetry && { 'rpt:telemetry-settings': link(telemetryPath) }),
      ...(interfaceTxAssignments && { 'rpt:tx-audio': link(siteTxAudioPath) }),
      'rpt:rx-audio': link('rx/audio/'), 'rpt:interface': link('interface/'), 'rpt:effective': link(effectiveSite),
    } }),
    [radioPath]: () => ({ configuration: { duplex_mode: duplex }, meta: metadata(), _links: {
      self: link(radioPath), profile: link(profilePath('radio')), 'rpt:effective': link('/api/v1/effective/site/radio/'),
    } }),
    [mount + '/effective/site/radio/']: () => ({ effective: { duplex_mode: duplex }, meta: metadata() }),
    ...(generalTelemetry && {
      [telemetryPath]: () => ({ configuration: telemetry, meta: metadata(), _links: {
        self: link(telemetryPath), profile: link(profilePath('telemetry-settings')), 'rpt:effective': link(effectivePath(telemetryPath)),
      } }),
      [effectivePath(telemetryPath)]: () => ({ effective: { duck_db: -20, ...telemetry }, meta: metadata() }),
    }),
    [portRadioPath]: () => ({ configuration: {}, meta: metadata(), _links: {
      self: link(portRadioPath), profile: link(profilePath('radio')), 'rpt:effective': link(effectivePort + 'radio/'),
    } }),
    [effectivePort + 'radio/']: () => ({ effective: { duplex_mode: duplex }, meta: metadata() }),
    [effectiveSite]: () => ({ effective: { enabled: true, ...site }, meta: metadata() }),
    [audioPath]: () => ({ configuration: audio, meta: metadata(), _links: {
      self: link(audioPath), profile: link(profilePath('rx-audio')),
      'rpt:effective': link(mount + '/effective/site/rx/audio/'),
    } }),
    [mount + '/effective/site/rx/audio/']: () => ({ effective: { enabled: false, input_gain_db: 0, ...audio },
      meta: { ...(staleAudioProjection ? { configuration_revision: 'fixture-1' } : metadata()),
        sources: { '/configuration/enabled': { kind: 'resource', href: audioPath } } }, _links: {} }),
    [interfacePath]: () => port && ({
      configuration: { gpio, ...(interfaceTxAssignments && { audio: hardwareAudio }) }, meta: metadata(), _links: {
        self: link(interfacePath), profile: link(profilePath('interface')), 'rpt:effective': link(effectiveInterface),
        ...(interfacePreview && { 'rpt:preview': link(interfacePreviewPath) }),
      },
    }),
    [effectiveInterface]: () => port && ({ effective: {
      gpio: { clip_led_pin: 2, ...gpio }, ...(interfaceTxAssignments && { audio: hardwareAudio }),
    }, meta: metadata() }),
    ...(interfaceTxAssignments && {
      [txAudioPath]: () => port && ({ configuration: txAudio, meta: metadata(), _links: {
        self: link(txAudioPath), profile: link(profilePath('tx-audio')), 'rpt:effective': link(effectivePath(txAudioPath)),
      } }),
      [effectivePath(txAudioPath)]: () => ({ effective: txAudio, meta: metadata() }),
      [siteTxAudioPath]: () => ({ configuration: {}, meta: metadata(), _links: {
        self: link(siteTxAudioPath), profile: link(profilePath('tx-audio')), 'rpt:effective': link(effectivePath(siteTxAudioPath)),
      } }),
      [effectivePath(siteTxAudioPath)]: () => ({ effective: { enabled: true }, meta: metadata() }),
    }),
    [portsPath]: () => ({ configuration: { members: port ? [portId] : [] }, _links: {
      self: link(portsPath), profile: link(profilePath('port-collection')),
      item: port ? [link(portPath)] : [],
    } }),
    [portPath]: () => port && ({ ...port, id: portId, meta: metadata(), _links: {
      self: link(portPath), profile: link(profilePath('port')), 'rpt:interface': link(interfacePath),
      'rpt:effective': link(effectivePort), 'rpt:status': link(portStatusPath),
      ...(setupServices.length && { 'rpt:protocols': link(protocolsPath) }),
      ...(generalRadio && { 'rpt:radio': link(portRadioPath) }),
      ...(interfaceTxAssignments && { 'rpt:tx-audio': link(txAudioPath) }),
    } }),
    [effectivePort]: () => port && ({ effective: { enabled: site.enabled ?? true, ...port.configuration }, meta: metadata() }),
    [portStatusPath]: () => port && ({ _links: {} }),
    [changesPath]: () => changes ? changes(revision) : ({ status: { active_revision: 'fixture-' + revision,
      desired_revision: 'fixture-' + revision, storage: 'ready', historical_activation: 'confirmed' } }),
  };
  const schema = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
  const savedServices = new Set();
  if (setupServices.length) resources[protocolsPath] = () => ({ _links: Object.fromEntries(setupServices.map(service =>
    ['rpt:' + service, link(protocolsPath + service + '/')])) });
  for (const service of setupServices) {
    const path = protocolsPath + service + '/';
    const currentId = () => replaceSetupService?.(service) ? replacementSetupAccountId : setupAccountId;
    const definition = { allstarlink: 'allstarlink', echolink: 'echolink', 'phone-patch': 'phonePatch' }[service];
    paths[path.slice(mount.length)] = { get: {}, ...(serviceWritable && { post: write(media, service) }) };
    const advertisedSchema = { ...configuration(schema.$defs[definition]), $defs: schema.$defs };
    schemas[service] = serviceSchema?.(service, advertisedSchema) ?? advertisedSchema;
    resources[path] = () => {
      const collection = { configuration: { members: savedServices.has(path) ? [currentId()] : [] },
        _links: { self: link(path), profile: link(profilePath(service)), item: savedServices.has(path) ? [link(path + currentId() + '/')] : [] } };
      return serviceCollection?.(service, collection, path) ?? collection;
    };
    for (const id of [setupAccountId, replacementSetupAccountId]) {
      const account = path + id + '/';
      resources[account] = () => savedServices.has(path) && id === currentId() && ({ id, _links: { self: link(account),
        ...(service === 'echolink' && { 'rpt:status': link(account + 'status/') }),
      } });
      if (service === 'echolink') resources[account + 'status/'] = () => ({ status: {
        registration: serviceRegistration ? serviceRegistration() : { registered: true, state: 'registered', fresh: true, available: true },
      } });
    }
  }
  schemas.radio = configuration({
    ...object({ duplex_mode: schema.$defs.radio.properties.duplex_mode }),
    ...(factoryRadio && { 'x-factory-defaults': factoryRadio }),
  });
  if (generalTelemetry) schemas['telemetry-settings'] = {
    ...configuration(object({ duck_db: schema.$defs.telemetry.properties.duck_db,
      ...(speechVoices && { speech: { $ref: '#/$defs/speechDefaults' } }),
    })),
    ...(speechVoices && { $defs: schema.$defs }),
  };
  schemas.interface = {
    ...configuration(object({
      gpio: schema.$defs.interface.properties.gpio,
      ...(interfaceTxAssignments && { audio: interfaceGains?.backend
        ? object({ backend: { type: 'string', enum: ['radio_interface', 'alsa', 'network_hub'] } })
        : schema.$defs.interface.properties.audio }),
    })),
    ...(interfaceTxAssignments && { $defs: schema.$defs }),
  };
  if (interfaceTxAssignments) schemas['tx-audio'] = {
    ...configuration({ $ref: '#/$defs/transmitAudio' }), $defs: schema.$defs,
  };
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
      const serviceReadStatus = pathname.startsWith(protocolsPath) && await beforeServiceRead?.(pathname);
      const failure = (pathname === audioPath && audioReadStatus?.(revision))
        || (pathname === mount + '/effective/site/rx/audio/' && effectiveAudioStatus?.(revision)) || serviceReadStatus;
      if (failure) return route.fulfill({ status: failure, json: { error: failure === 403 ? 'forbidden' : 'storage_fault' } });
      const body = resources[pathname]?.();
      return route.fulfill({ status: body ? 200 : 404, headers: { ETag: validator(revision) }, json: body ?? {} });
    }
    const body = request.postDataJSON();
    const etag = request.headers()['if-match'];
    calls.push({ method, pathname, body, etag, csrf: request.headers()['x-csrf-token'] });
    if (interfacePreview && pathname.startsWith(interfacePreviewPath)) {
      if (method === 'DELETE') return route.fulfill({ status: 204 });
      return route.fulfill({ headers: { ETag: '"interface-preview"' }, json: { phase: 'applied', lease_seconds: 60 } });
    }
    if (stale && (revision === 1 || stale === 'twice' && revision === 2)) {
      if (stale === true) audio = { ...audio, input_gain_db: 2 };
      else site.name = 'Updated fixture station ' + revision;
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
    if (method === 'PATCH' && pathname === telemetryPath && generalTelemetry) {
      for (const { op, path, value } of body) {
        const [group, field, setting] = path.split('/').slice(2);
        const parent = setting ? telemetry[group][field] : field ? telemetry[group] : telemetry;
        const key = setting ?? field ?? group;
        if (op === 'remove') delete parent[key];
        else parent[key] = value;
      }
      revision++;
      return route.fulfill({ status: 202, json: receipt(telemetryPath, sitePath) });
    }
    if (method === 'PATCH' && pathname === radioPath) {
      duplex = body[0].value;
      revision++;
      return route.fulfill({ status: 202, json: receipt(radioPath, sitePath) });
    }
    if (method === 'PATCH' && pathname === sitePath) {
      patchMetadata(site, body);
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
      if (audioNoContent) return route.fulfill({ status: 204 });
      return route.fulfill({ status: 202, json: receipt(audioPath, sitePath) });
    }
    if (method === 'PATCH' && pathname === interfacePath) {
      for (const { op, path, value } of body) {
        const key = path.split('/').at(-1);
        const target = path.startsWith('/configuration/audio/') ? hardwareAudio : gpio;
        if (op === 'remove') delete target[key];
        else target[key] = value;
      }
      revision++;
      return route.fulfill({ status: 202, json: receipt(interfacePath, portPath) });
    }
    if (method === 'PATCH' && pathname === txAudioPath && interfaceTxAssignments) {
      for (const { op, path, value } of body) {
        const key = path.split('/').at(-1);
        expect(['output_a_assignment', 'output_b_assignment']).toContain(key);
        if (op === 'remove') delete txAudio[key];
        else txAudio[key] = value;
      }
      revision++;
      return route.fulfill({ status: 202, json: receipt(txAudioPath, portPath) });
    }
    if (method === 'PATCH' && pathname === portPath && port) {
      patchMetadata(port.configuration, body);
      revision++;
      return route.fulfill({ status: 202, json: receipt(portPath, portsPath),
        ...(portReceiptLocation && { headers: { Location: portReceiptLocation } }) });
    }
    if (method === 'POST' && pathname === portsPath) {
      port = body;
      revision++;
      return route.fulfill({ status: 201, headers: { Location: portPath }, json: receipt(portPath, portsPath) });
    }
    if (method === 'POST' && setupServices.some(service => pathname === protocolsPath + service + '/')) {
      if (pathname === protocolsPath + deniedSetupService + '/') {
        return route.fulfill({ status: 403, json: { error: 'forbidden' } });
      }
      const rejected = serviceWriteStatus?.(pathname);
      if (rejected) return route.fulfill({ status: rejected, json: { error: 'storage_fault' } });
      savedServices.add(pathname);
      revision++;
      if (pathname === protocolsPath + uncertainSetupService + '/') {
        return route.fulfill({ status: 503, json: { error: 'durability_unknown' } });
      }
      if (pathname === protocolsPath + malformedSetupService + '/') {
        return route.fulfill({ status: 201, contentType: 'application/hal+json', body: '{' });
      }
      const saved = { ...receipt(pathname + setupAccountId + '/', pathname), created: setupAccountId };
      return route.fulfill({ status: 201, json: serviceReceipt?.(saved, pathname) ?? saved,
        ...(serviceCreateLocation && { headers: { Location: pathname + setupAccountId + '/' } }) });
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

test('General Settings shares its actions across the station and radio drafts', async ({ page }) => {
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
  await expect(page).toHaveTitle('General Settings | Repeater annex');
  await expect.poll(() => calls.map(({ pathname, etag }) => [pathname, etag])).toEqual([
    [sitePath, validator(1)], [radioPath, validator(2)],
  ]);
  await expect(duplex.locator('option:checked')).toHaveText('Full duplex');
  await expect(save).toBeFocused();
  await reset.click();
  await save.click();
  await expect.poll(() => calls.at(-1).body).toEqual([{ op: 'remove', path: '/configuration/duplex_mode' }]);
});

test('General Settings includes telemetry settings in its shared Save and redirects the old telemetry page', async ({ page }) => {
  const calls = await installAuthoring(page, { generalRadio: true, generalTelemetry: true });
  await page.goto('/?view=configuration&task=telemetry-settings');
  const main = page.getByRole('main');
  await expect(main.getByRole('heading', { name: 'General Settings', exact: true, level: 1 })).toBeVisible();
  await expect.poll(() => new URL(page.url()).search).toBe('?view=configuration');
  await expect(main.getByRole('heading', { name: 'Telemetry settings', exact: true, level: 2 })).toBeVisible();
  const name = main.getByRole('textbox', { name: 'Site display name' });
  const duplex = main.getByRole('combobox', { name: 'Duplex mode', exact: true });
  const duck = main.getByRole('spinbutton', { name: 'Duck (dB)', exact: true });
  const save = main.getByRole('button', { name: 'Save', exact: true });
  const discard = main.getByRole('button', { name: 'Discard draft', exact: true });
  const reset = main.getByRole('button', { name: 'Reset to Defaults', exact: true });
  for (const control of [save, discard, reset]) await expect(control).toHaveCount(1);
  await expect(duck).toHaveValue('-20');
  await expect(save).toBeDisabled();

  await duck.fill('-15');
  await discard.press('Enter');
  await expect(duck).toHaveValue('-20');
  expect(calls).toHaveLength(0);

  await name.fill('Telemetry site');
  await duplex.selectOption({ label: 'Full duplex' });
  await duck.fill('-30');
  await save.press('Enter');
  await expect(main.getByText(/Active revision.*fixture-4/).first()).toBeVisible();
  await expect(save).toBeDisabled();
  expect(calls.map(call => call.etag)).toEqual([validator(1), validator(2), validator(3)]);
  expect(calls).toEqual(expect.arrayContaining([
    expect.objectContaining({ method: 'PATCH', pathname: sitePath,
      body: [{ op: 'replace', path: '/configuration/name', value: 'Telemetry site' }] }),
    expect.objectContaining({ method: 'PATCH', pathname: telemetryPath,
      body: [{ op: 'replace', path: '/configuration/duck_db', value: -30 }] }),
    expect.objectContaining({ method: 'PATCH', pathname: radioPath,
      body: [{ op: 'replace', path: '/configuration/duplex_mode', value: 'full' }] }),
  ]));
  await expect(duck).toHaveValue('-30');
  await expect(duplex.locator('option:checked')).toHaveText('Full duplex');
});

const installedSpeechVoices = [
  { id: 'amy-sherpa', provider: 'sherpa', name: 'Amy', model: '/voices/amy.onnx',
    sample_rate_hz: 22050, managed: false, ready: true },
  { id: 'lessac-sherpa', provider: 'sherpa', name: 'Lessac', model: '/voices/lessac.onnx',
    sample_rate_hz: 22050, managed: false, ready: true },
  { id: 'slt-rhvoice', provider: 'rhvoice', name: 'SLT', model: '/opt/rpt-advanced-tts/voices/rhvoice-en-US',
    sample_rate_hz: 24000, managed: false, ready: true },
  { id: 'unfinished-voice', provider: 'dectalk', name: 'Unavailable voice', model: '/voices/unavailable-model',
    sample_rate_hz: 11025, managed: false, ready: false },
];

test('General Settings filters installed voices by provider and saves one telemetry update', async ({ page }) => {
  const calls = await installAuthoring(page, {
    generalTelemetry: true, speechVoices: installedSpeechVoices, uploadSpeechModels: true,
  });
  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const provider = main.getByRole('combobox', { name: 'Text-to-speech provider', exact: true });
  const model = main.getByRole('combobox', { name: 'Model', exact: true });
  await expect(provider.locator('option:checked')).toHaveText('Sherpa');
  await expect(model.getByRole('option')).toHaveText(['Amy', 'Lessac']);
  await expect(model.locator('option:checked')).toHaveText('Amy');
  await expect(provider.getByRole('option', { name: 'DECtalk' })).toHaveCount(0);
  await expect(main.getByRole('button', { name: 'Manage speech models', exact: true })).toHaveCount(0);

  await model.selectOption({ label: 'Lessac' });
  await expect(model.locator('option:checked')).toHaveText('Lessac');
  await provider.selectOption({ label: 'RHVoice' });
  await expect(model).toHaveCount(0);
  const voice = main.getByRole('combobox', { name: 'Voice', exact: true });
  await expect(voice.getByRole('option')).toHaveText(['SLT']);
  await expect(voice.locator('option:checked')).toHaveText('SLT');
  const speed = main.getByRole('combobox', { name: 'Speech speed', exact: true });
  const level = main.getByRole('spinbutton', { name: 'Speech level (dB)', exact: true });
  await expect(speed.getByRole('option')).toHaveText(['Slow', 'Medium', 'Fast']);
  await expect(speed.locator('option:checked')).toHaveText('Medium');
  await speed.selectOption({ label: 'Slow' });
  await level.fill('-3');
  expect(calls).toHaveLength(0);
  const save = main.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toHaveCount(1);
  await save.press('Enter');
  await expect(main.getByText(/Active revision.*fixture-2/).first()).toBeVisible();
  await expect(save).toBeDisabled();
  expect(calls).toEqual([expect.objectContaining({ method: 'PATCH', pathname: telemetryPath, etag: validator(1), body: [
    { op: 'replace', path: '/configuration/speech/level_db', value: -3 },
    { op: 'replace', path: '/configuration/speech/timing/speed', value: 'slow' },
    { op: 'replace', path: '/configuration/speech/voice', value: installedSpeechVoices[2].model },
  ] })]);
  await expect(provider.locator('option:checked')).toHaveText('RHVoice');
  await expect(voice.locator('option:checked')).toHaveText('SLT');
});

for (const catalogState of ['empty', 'inaccessible', 'unadvertised']) {
  test('The ' + catalogState + ' speech catalog leaves other telemetry settings editable', async ({ page }) => {
    const calls = await installAuthoring(page, {
      generalTelemetry: true, speechVoices: installedSpeechVoices, discoverSpeechVoices: catalogState !== 'unadvertised',
    });
    const catalogRequests = [];
    await page.route('**' + speechVoicesPath, route => {
      catalogRequests.push(route.request().method());
      return catalogState === 'inaccessible'
        ? route.fulfill({ status: 403, json: { error: 'forbidden' } })
        : route.fulfill({ json: { _links: { self: link(speechVoicesPath) }, upload_supported: false } });
    });
    const catalog = catalogState === 'unadvertised' ? null
      : page.waitForResponse(response => new URL(response.url()).pathname === speechVoicesPath);
    await page.goto('/?view=configuration');
    await catalog;
    const main = page.getByRole('main');
    const provider = main.getByRole('combobox', { name: 'Text-to-speech provider', exact: true });
    const error = main.getByRole('alert').filter({ hasText: 'Could not load installed voices.' });
    if (catalogState === 'unadvertised') {
      await expect(error).toHaveCount(0);
      await expect(provider).toHaveCount(0);
      await expect(main.getByRole('textbox', { name: 'Speech voice', exact: true })).toHaveValue(installedSpeechVoices[0].model);
    } else if (catalogState === 'empty') {
      await expect(error).toHaveCount(0);
      await expect(provider.locator('option:checked')).toHaveText('Current controller voice');
    } else await expect(error).toBeVisible();
    if (catalogState !== 'unadvertised') await expect(provider).toBeDisabled();
    const level = main.getByRole('spinbutton', { name: 'Speech level (dB)', exact: true });
    await level.fill('-3');
    await main.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await expect(main.getByText(/Active revision.*fixture-2/).first()).toBeVisible();
    expect(calls).toEqual([expect.objectContaining({ method: 'PATCH', pathname: telemetryPath, body: [
      { op: 'replace', path: '/configuration/speech/level_db', value: -3 },
    ] })]);
    if (catalogState === 'unadvertised') expect(catalogRequests).toHaveLength(0);
  });
}

test('switching settings scope cancels a pending site voice catalog and returning loads it afresh', async ({ page }) => {
  const calls = await installAuthoring(page, {
    configuredPort: true, multiport: true, generalTelemetry: true, speechVoices: installedSpeechVoices,
  });
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let reads = 0;
  await page.route('**' + speechVoicesPath, async route => {
    if (++reads === 1) {
      started.resolve(route.request());
      await release.promise;
      return route.abort();
    }
    return route.fulfill({ json: { upload_supported: false, _links: { self: link(speechVoicesPath) },
      _embedded: { item: installedSpeechVoices } } });
  });

  await page.goto('/?view=configuration');
  try {
    const original = await started.promise;
    const canceled = page.waitForEvent('requestfailed', request => request === original);
    await openPortConfiguration(page, 'Fixture port');
    await canceled;
  } finally {
    release.resolve();
  }

  await openNavigationPage(page, 'Controller Settings', 'General Settings');
  const main = page.getByRole('main');
  const provider = main.getByRole('combobox', { name: 'Text-to-speech provider', exact: true });
  await expect(provider.locator('option:checked')).toHaveText('Sherpa');
  await expect(main.getByRole('combobox', { name: 'Model', exact: true }).locator('option:checked')).toHaveText('Amy');
  await expect(main.getByRole('alert').filter({ hasText: 'Could not load installed voices.' })).toHaveCount(0);
  expect(reads).toBe(2);
  expect(calls).toHaveLength(0);
});

test('General Settings uploads paired voice files in conditional chunks and removes the managed model', async ({ page }) => {
  const configurationCalls = await installAuthoring(page, {
    generalTelemetry: true, speechVoices: installedSpeechVoices, uploadSpeechModels: true,
  });
  const member = speechVoicesPath + 'test-managed/';
  const modelName = 'test-managed';
  const chunkSize = 512 * 1024;
  const modelBytes = Buffer.alloc(chunkSize + 3, 0x32);
  const modelConfig = { audio: { sample_rate: 22050 } };
  const firstChunk = Promise.withResolvers();
  const lastChunk = Promise.withResolvers();
  const writes = [];
  let uploaded;
  let offset = 0;
  let deleteAttempts = 0;
  const etag = () => '"speech-' + offset + '"';
  await page.route('**' + speechVoicesPath + '**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET' && pathname === speechVoicesPath) {
      return route.fulfill({ json: { upload_supported: true,
        _embedded: { item: [...installedSpeechVoices, ...(uploaded ? [uploaded] : [])] },
        _links: { self: link(speechVoicesPath) } } });
    }
    if (method === 'GET' && pathname === member && uploaded) {
      return route.fulfill({ headers: { ETag: etag() }, json: uploaded });
    }
    const body = request.postDataJSON();
    const validator = request.headers()['if-match'];
    writes.push({ method, pathname, etag: validator, body });
    if (method === 'POST' && pathname === speechVoicesPath && !uploaded) {
      uploaded = { id: modelName, provider: 'sherpa', name: modelName, model: '/voices/' + modelName + '.onnx',
        sample_rate_hz: 22050, managed: true, ready: false, _links: { self: link(member) } };
      return route.fulfill({ status: 201, headers: { ETag: etag(), Location: member }, json: uploaded });
    }
    if (pathname !== member || !uploaded) return route.fulfill({ status: 404, json: {} });
    if (validator !== etag()) return route.fulfill({ status: 412, json: {} });
    if (method === 'PATCH') {
      if (body[0]?.value !== offset) return route.fulfill({ status: 409, json: {} });
      await (offset === 0 ? firstChunk : lastChunk).promise;
      offset += Buffer.from(body[1].value, 'base64').length;
      uploaded = { ...uploaded, ready: offset === modelBytes.length };
      return route.fulfill({ headers: { ETag: etag() }, json: uploaded });
    }
    if (method === 'DELETE') {
      if (++deleteAttempts === 1) return route.fulfill({ status: 409, json: { error: 'model_in_use' } });
      uploaded = undefined;
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({ status: 405, json: {} });
  });

  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const manager = main.getByRole('button', { name: 'Manage speech models', exact: true });
  await manager.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Manage speech models', exact: true });
  const model = dialog.getByLabel('Model (.onnx)', { exact: true });
  const settings = dialog.getByLabel('Model settings (.onnx.json)', { exact: true });
  const upload = dialog.getByRole('button', { name: 'Upload', exact: true });
  const modelFile = modelName + '.onnx';
  const sidecar = { mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(modelConfig)) };
  await model.setInputFiles({ name: modelFile, mimeType: 'application/octet-stream', buffer: modelBytes });
  await settings.setInputFiles({ name: 'unmatched.onnx.json', ...sidecar });
  await expect(upload).toBeDisabled();
  await expect(dialog.getByText('Select the settings file that matches the model.')).toBeVisible();
  await settings.setInputFiles({ name: modelFile + '.json', ...sidecar });
  await expect(upload).toBeEnabled();
  expect(writes).toHaveLength(0);
  const progress = dialog.getByRole('progressbar');
  try {
    await upload.press('Enter');
    await expect(progress).toBeVisible();
    await expect(progress).toHaveJSProperty('max', modelBytes.length);
    await expect(progress).toHaveJSProperty('value', 0);
    await expect(dialog.getByRole('button', { name: 'Close', exact: true })).toBeDisabled();
    await page.keyboard.press('Escape');
    await expect(progress).toBeVisible();
    firstChunk.resolve();
    await expect(progress).toHaveJSProperty('value', chunkSize);
    await expect(progress).toHaveJSProperty('max', modelBytes.length);
  } finally {
    firstChunk.resolve();
    lastChunk.resolve();
  }
  await expect(progress).toHaveCount(0);
  const table = dialog.getByRole('table', { name: 'Uploaded speech models', exact: true });
  const added = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name: modelName, exact: true }) });
  await expect(added).toBeVisible();
  expect(writes).toEqual([
    { method: 'POST', pathname: speechVoicesPath, etag: undefined,
      body: { configuration: { name: modelName, bytes: modelBytes.length, model_config: modelConfig } } },
    ...[0, chunkSize].map(offset => ({
      method: 'PATCH', pathname: member, etag: '"speech-' + offset + '"',
      body: [
        { op: 'test', path: '/offset', value: offset },
        { op: 'add', path: '/chunk', value: modelBytes.subarray(offset, offset + chunkSize).toString('base64') },
      ],
    })),
  ]);
  await expect(table.getByRole('rowheader', { name: 'Amy', exact: true })).toHaveCount(0);
  await added.getByRole('button', { name: /^Remove .*test-managed/ }).press('Enter');
  expect(writes).toHaveLength(3);
  const confirmRemove = added.getByRole('button', { name: /^Confirm removal of .*test-managed/ });
  await confirmRemove.press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('This model is in use. Choose another voice before removing it.');
  await expect(added).toBeVisible();
  await expect(confirmRemove).toBeEnabled();
  expect(writes).toHaveLength(4);
  await confirmRemove.press('Enter');
  await expect(added).toHaveCount(0);
  expect(writes.at(-1)).toEqual({ method: 'DELETE', pathname: member, etag: '"speech-' + modelBytes.length + '"', body: null });
  expect(configurationCalls).toHaveLength(0);
  await dialog.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(manager).toBeFocused();
});

test('an incomplete model upload leaves the active speech voice and draft visible', async ({ page }) => {
  const configurationCalls = await installAuthoring(page, {
    generalTelemetry: true, speechVoices: installedSpeechVoices, uploadSpeechModels: true,
  });
  const modelName = 'trial-voice';
  const member = speechVoicesPath + modelName + '/';
  const etag = '"voice-draft"';
  let draft;
  const writes = [];
  await page.route('**' + speechVoicesPath + '**', route => {
    const request = route.request();
    const method = request.method();
    const path = new URL(request.url()).pathname;
    if (method === 'GET' && path === speechVoicesPath) {
      return route.fulfill({ json: { upload_supported: true, _links: { self: link(speechVoicesPath) },
        _embedded: { item: [...installedSpeechVoices, ...(draft ? [draft] : [])] } } });
    }
    writes.push({ method, path, validator: request.headers()['if-match'], body: request.postDataJSON() });
    if (method === 'POST' && path === speechVoicesPath && !draft) {
      draft = { id: modelName, provider: 'sherpa', name: modelName, model: '/voices/' + modelName + '.onnx',
        managed: true, ready: false, _links: { self: link(member) } };
      return route.fulfill({ status: 201, headers: { ETag: etag }, json: draft });
    }
    if (method === 'PATCH' && path === member) return route.fulfill({ headers: { ETag: etag }, json: draft });
    return route.fallback();
  });
  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const manager = main.getByRole('button', { name: 'Manage speech models', exact: true });
  await manager.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Manage speech models', exact: true });
  const model = dialog.getByLabel('Model (.onnx)', { exact: true });
  const settings = dialog.getByLabel('Model settings (.onnx.json)', { exact: true });
  const upload = dialog.getByRole('button', { name: 'Upload', exact: true });
  const file = { name: modelName + '.onnx', mimeType: 'application/octet-stream', buffer: Buffer.from([1, 2, 3]) };
  const modelConfig = { audio: { sample_rate: 22050 } };
  const sidecar = { name: file.name + '.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(modelConfig)) };
  await model.setInputFiles(file);
  await settings.setInputFiles(sidecar);
  await expect(upload).toBeEnabled();
  for (const [control, selected] of [[model, file], [settings, sidecar]]) {
    await control.setInputFiles([]);
    await expect(upload).toBeDisabled();
    await control.setInputFiles(selected);
    await expect(upload).toBeEnabled();
  }
  expect(writes).toHaveLength(0);

  await upload.press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('The controller could not complete the model change.');
  await expect(dialog.getByRole('rowheader', { name: /trial-voice.*incomplete/ })).toBeVisible();
  expect(writes).toEqual([
    { method: 'POST', path: speechVoicesPath, validator: undefined,
      body: { configuration: { name: modelName, bytes: file.buffer.length, model_config: modelConfig } } },
    { method: 'PATCH', path: member, validator: etag,
      body: [{ op: 'test', path: '/offset', value: 0 }, { op: 'add', path: '/chunk', value: file.buffer.toString('base64') }] },
  ]);
  await dialog.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  const selected = main.getByRole('combobox', { name: 'Model', exact: true });
  await expect(selected.locator('option:checked')).toHaveText('Amy');
  await expect(selected.getByRole('option', { name: modelName })).toHaveCount(0);
  expect(configurationCalls).toHaveLength(0);
});

test('General Settings places port removal after its shared settings actions', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, generalRadio: true });
  await page.goto('/?view=configuration&port=' + portId);
  const main = page.getByRole('main');
  const actions = main.getByRole('button', { name: /^(Save|Reset to Defaults|Discard draft|Remove resource)$/ });
  await expect(actions).toHaveText(['Save', 'Reset to Defaults', 'Discard draft', 'Remove resource']);
  const remove = main.getByRole('button', { name: 'Remove resource', exact: true });
  const confirm = main.getByRole('button', { name: 'Confirm resource removal', exact: true });
  await remove.press('Enter');
  await expect(confirm).toBeFocused();
  await main.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
  await expect(remove).toBeFocused();
  expect(calls).toHaveLength(0);

  await remove.press('Enter');
  await confirm.press('Enter');
  await expect.poll(() => calls.map(({ method, pathname, etag }) => ({ method, pathname, etag }))).toEqual([
    { method: 'DELETE', pathname: portPath, etag: validator(1) },
  ]);
});

test('a voice upload that remains incomplete is reported and never selected', async ({ page }) => {
  const configurationCalls = await installAuthoring(page, {
    generalTelemetry: true, speechVoices: installedSpeechVoices, uploadSpeechModels: true,
  });
  const member = speechVoicesPath + 'voice-draft/';
  const writes = [];
  let draft;
  let creates = 0;
  await page.route('**' + speechVoicesPath + '**', route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET' && pathname === speechVoicesPath) {
      return route.fulfill({ json: { upload_supported: true,
        _embedded: { item: [...installedSpeechVoices, ...(draft ? [draft] : [])] },
        _links: { self: link(speechVoicesPath) } } });
    }
    const body = request.postDataJSON();
    writes.push({ method, pathname, etag: request.headers()['if-match'], body });
    if (method === 'POST' && pathname === speechVoicesPath) {
      if (++creates === 1) return route.fulfill({ status: 201, json: {} });
      draft = { id: 'voice-draft', provider: 'sherpa', name: 'voice-draft', model: '/voices/voice-draft.onnx',
        sample_rate_hz: 22050, managed: true, ready: false, _links: { self: link(member) } };
      return route.fulfill({ status: 201, headers: { ETag: '"voice-upload-start"' }, json: draft });
    }
    if (method === 'PATCH' && pathname === member) {
      return route.fulfill({ headers: { ETag: '"voice-upload-incomplete"' }, json: draft });
    }
    return route.fulfill({ status: 405, json: {} });
  });

  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const manager = main.getByRole('button', { name: 'Manage speech models', exact: true });
  await manager.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Manage speech models', exact: true });
  const bytes = Buffer.from([0x32, 0x33, 0x34]);
  const modelConfig = { audio: { sample_rate: 22050 } };
  await dialog.getByLabel('Model (.onnx)', { exact: true }).setInputFiles({
    name: 'voice-draft.onnx', mimeType: 'application/octet-stream', buffer: bytes,
  });
  await dialog.getByLabel('Model settings (.onnx.json)', { exact: true }).setInputFiles({
    name: 'voice-draft.onnx.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(modelConfig)),
  });
  const upload = dialog.getByRole('button', { name: 'Upload', exact: true });
  const alert = dialog.getByRole('alert');
  const create = { method: 'POST', pathname: speechVoicesPath, etag: undefined,
    body: { configuration: { name: 'voice-draft', bytes: bytes.length, model_config: modelConfig } } };
  await upload.press('Enter');
  await expect(alert).toHaveText('The controller could not complete the model change.');
  await expect(upload).toBeEnabled();
  expect(writes).toEqual([create]);
  await upload.press('Enter');
  await expect(alert).toHaveText('The controller could not complete the model change.');
  const row = dialog.getByRole('row').filter({
    has: page.getByRole('rowheader', { name: /voice-draft.*\(incomplete\)/ }),
  });
  await row.getByRole('button', { name: /^Remove .*voice-draft/ }).press('Enter');
  await row.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
  await expect(row.getByRole('button', { name: /^Remove .*voice-draft/ })).toBeVisible();
  await dialog.getByRole('button', { name: 'Close', exact: true }).press('Enter');
  await expect(manager).toBeFocused();
  await expect(main.getByRole('option', { name: 'voice-draft', exact: true })).toHaveCount(0);
  expect(configurationCalls).toHaveLength(0);
  expect(writes).toEqual([
    create,
    create,
    { method: 'PATCH', pathname: member, etag: '"voice-upload-start"', body: [
      { op: 'test', path: '/offset', value: 0 },
      { op: 'add', path: '/chunk', value: bytes.toString('base64') },
    ] },
  ]);
});

test('removing a voice waits for the controller to advertise its member URL', async ({ page }) => {
  const configurationCalls = await installAuthoring(page, {
    generalTelemetry: true, speechVoices: installedSpeechVoices, uploadSpeechModels: true,
  });
  const member = speechVoicesPath + 'retired-voice/';
  const model = { id: 'retired-voice', provider: 'sherpa', name: 'Old local voice',
    model: '/voices/retired-voice.onnx', managed: true, ready: true };
  const removed = [];
  let reads = 0;
  await page.route('**' + speechVoicesPath + '**', route => {
    const request = route.request();
    const method = request.method();
    const path = new URL(request.url()).pathname;
    if (method === 'GET' && path === speechVoicesPath) {
      const voice = ++reads === 1 ? model : { ...model, name: 'Archived local voice', _links: { self: link(member) } };
      return route.fulfill({ json: { upload_supported: false, _links: { self: link(speechVoicesPath) },
        _embedded: { item: [...installedSpeechVoices, ...(removed.length ? [] : [voice])] } } });
    }
    if (method === 'GET' && path === member) {
      return route.fulfill({ headers: { ETag: '"archive-1"' }, json: { ...model, _links: { self: link(member) } } });
    }
    if (method === 'DELETE') {
      removed.push({ path, etag: request.headers()['if-match'] });
      return route.fulfill({ status: 204 });
    }
    return route.fallback();
  });

  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  await main.getByRole('button', { name: 'Manage speech models', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Manage speech models', exact: true });
  await dialog.getByRole('button', { name: /^Remove .*Old local voice/ }).press('Enter');
  await dialog.getByRole('button', { name: /^Confirm removal of .*Old local voice/ }).press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('The controller could not complete the model change.');
  expect(removed).toHaveLength(0);
  await dialog.getByRole('button', { name: /^Confirm removal of .*Archived local voice/ }).press('Enter');
  await expect(dialog.getByRole('table', { name: 'Uploaded speech models', exact: true })).toHaveCount(0);
  expect(removed).toEqual([{ path: member, etag: '"archive-1"' }]);
  expect(configurationCalls).toHaveLength(0);
});

test('browser Back cancels a pending speech upload when moving to port settings', async ({ page }) => {
  const calls = await installAuthoring(page, {
    configuredPort: true, multiport: true, generalTelemetry: true,
    speechVoices: installedSpeechVoices, uploadSpeechModels: true,
  });
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const writes = [];
  await page.route('**' + speechVoicesPath + '**', async route => {
    const request = route.request();
    if (request.method() === 'GET') return route.fulfill({ json: {
      upload_supported: true, _links: { self: link(speechVoicesPath) }, _embedded: { item: installedSpeechVoices },
    } });
    writes.push(request.method());
    if (request.method() !== 'POST') return route.fulfill({ status: 405 });
    started.resolve(request);
    await release.promise;
    return route.abort();
  });

  await page.goto('/?view=configuration&port=' + portId);
  await expect(page.getByRole('heading', { name: 'Port settings', exact: true })).toBeVisible();
  await openNavigationPage(page, 'Controller Settings', 'General Settings');
  await page.getByRole('button', { name: 'Manage speech models', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Manage speech models', exact: true });
  await dialog.getByLabel('Model (.onnx)', { exact: true })
    .setInputFiles({ name: 'test.onnx', mimeType: 'application/octet-stream', buffer: Buffer.from([1, 2, 3]) });
  await dialog.getByLabel('Model settings (.onnx.json)', { exact: true })
    .setInputFiles({ name: 'test.onnx.json', mimeType: 'application/json', buffer: Buffer.from('{}') });
  try {
    await dialog.getByRole('button', { name: 'Upload', exact: true }).press('Enter');
    const pending = await started.promise;
    const canceled = page.waitForEvent('requestfailed', request => request === pending);
    await expect(dialog.getByRole('progressbar')).toBeVisible();
    for (let index = 0; index < 3 && !new URL(page.url()).searchParams.has('port'); index++) await page.goBack();
    await expect(page.getByRole('heading', { name: 'Port settings', exact: true })).toBeVisible();
    await expect(dialog).toHaveCount(0);
    await canceled;
  } finally {
    release.resolve();
  }
  expect(writes).toEqual(['POST']);
  expect(calls).toHaveLength(0);
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('General Settings does not remove the only single-mode port', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, generalRadio: true, multiport: false });
  await page.goto('/?view=configuration&port=' + portId);
  const main = page.getByRole('main');
  await expect(main.getByRole('textbox', { name: 'Port display name', exact: true })).toHaveValue('Fixture port');
  await expect(main.getByRole('button', { name: 'Save', exact: true })).toBeVisible();
  await expect(main.getByRole('button', { name: 'Remove resource', exact: true })).toHaveCount(0);
  expect(calls).toHaveLength(0);
});

test('General Settings distinguishes the site port default from a port override and resets each scope', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true });
  const general = '/?view=configuration';
  const siteDefault = page.getByRole('checkbox', { name: 'Enable ports by default', exact: true });
  const portEnabled = page.getByRole('checkbox', { name: 'Port Enabled', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const reset = page.getByRole('button', { name: 'Reset to Defaults', exact: true });
  await page.goto(general);
  await expect(siteDefault).toBeChecked();
  await expect(page.getByRole('checkbox', { name: /Site.*Enabled/u })).toHaveCount(0);
  await siteDefault.uncheck();
  await save.click();
  await expect(page.getByText(/Desired revision.*fixture-2.*was saved/)).toHaveCount(1);

  await page.goto(general + '&port=' + portId);
  await expect(portEnabled).toBeVisible();
  await expect(portEnabled).not.toBeChecked();
  await expect(siteDefault).toHaveCount(0);
  await portEnabled.check();
  await save.click();
  await expect(page.getByText(/Desired revision.*fixture-3.*was saved/)).toHaveCount(1);
  await reset.click();
  await save.click();
  await expect(portEnabled).not.toBeChecked();
  await expect(page.getByText(/Desired revision.*fixture-4.*was saved/)).toHaveCount(1);

  await page.goto(general);
  await expect(siteDefault).not.toBeChecked();
  await reset.click();
  await save.click();
  await expect(siteDefault).toBeChecked();
  await expect(page.getByText(/Desired revision.*fixture-5.*was saved/)).toHaveCount(1);
  expect(calls.map(({ method, pathname, body, etag }) => [method, pathname, body, etag])).toEqual([
    ['PATCH', sitePath, [{ op: 'add', path: '/configuration/enabled', value: false }], validator(1)],
    ['PATCH', portPath, [{ op: 'add', path: '/configuration/enabled', value: true }], validator(2)],
    ['PATCH', portPath, [{ op: 'remove', path: '/configuration/enabled' }], validator(3)],
    ['PATCH', sitePath, [{ op: 'remove', path: '/configuration/enabled' }], validator(4)],
  ]);
});

test('General Settings validates both drafts and preserves the radio conflict after a successful site write', async ({ page }) => {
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
  await expect(page).toHaveTitle('General Settings | Annex');
  await expect(duplex.locator('option:checked')).toHaveText('Full duplex');
  expect(calls.map(({ pathname, etag }) => [pathname, etag])).toEqual([
    [sitePath, validator(1)], [radioPath, validator(1)],
  ]);
});

async function exposePortStation(page, resources, metadata) {
  await page.route('**' + portPath, route => route.fulfill({ json: {
    id: portId, key: 'fixture-port', configuration: { name: 'Fixture port', inherit_from: 'site', ...metadata },
    _links: Object.fromEntries(resources.map(([relation, path]) => ['rpt:' + relation, link(portPath + path)])),
  } }));
  for (const [, path, body] of resources) {
    await page.route('**' + portPath + path, route => route.fulfill(
      body ? { json: body } : { status: 403, json: { error: 'forbidden' } },
    ));
  }
}

for (const [name, relation, path, body, metadata] of [
  ['an announcement', 'announcements', 'telemetry/announcements/', { _links: { item: link(portPath + 'telemetry/announcements/recording/') } }],
  ['a DTMF override', 'command', 'command/', { configuration: { terminator: 'A' } }],
  ['a telemetry override', 'telemetry-settings', 'telemetry/settings/', { configuration: { duck_db: -14 } }],
  ['a PTT hangtime override', 'tx-signaling', 'tx/signaling/', { configuration: { ptt: { timing: { hang_ms: 0 } } } }],
  ['a CTCSS hangtime override', 'tx-signaling', 'tx/signaling/', { configuration: { ctcss: { timing: { hang_ms: 100 } } } }],
  ['an alarm', 'alarms', 'automation/alarms/', { _links: { item: [link(portPath + 'automation/alarms/contact/')] } }],
  ['a callsign override', null, null, null, { callsign: 'N0FIX' }],
  ['a language override', null, null, null, { language: 'en-US' }],
]) {
  test('switching to single-port confirms before saving with ' + name, async ({ page }) => {
    const calls = await installAuthoring(page, { configuredPort: true, multiport: true, generalRadio: true });
    await exposePortStation(page, relation ? [[relation, path, body]] : [], metadata);
    await page.goto('/?view=configuration');
    const multiport = page.getByRole('checkbox', { name: 'Multiport', exact: true });
    const save = page.getByRole('button', { name: 'Save', exact: true });
    const dialog = page.getByRole('dialog', { name: 'Switch to single-port mode' });
    await multiport.uncheck();
    await page.getByRole('combobox', { name: 'Duplex mode', exact: true }).selectOption({ label: 'Full duplex' });
    await save.press('Enter');
    await expect(dialog).toBeVisible();
    expect(calls).toEqual([]);
    await dialog.getByRole('button', { name: 'Cancel', exact: true }).press('Enter');
    await expect(dialog).toHaveCount(0);
    await expect(save).toBeFocused();
    expect(calls).toEqual([]);

    await save.press('Enter');
    await dialog.getByRole('button', { name: 'Switch to single-port', exact: true }).press('Enter');
    await expect.poll(() => calls.map(({ pathname }) => pathname)).toEqual([sitePath, radioPath]);
    expect(calls[0].body).toEqual([{ op: 'replace', path: '/configuration/multiport', value: false }]);
    await expect(dialog).toHaveCount(0);
  });
}

test('backing out of single-port confirmation closes it and leaves the draft unsaved', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await exposePortStation(page, [['command', 'command/', { configuration: { terminator: 'A' } }]]);
  await page.goto('/');
  await openNavigationPage(page, 'Controller Settings', 'General Settings');
  const multiport = page.getByRole('checkbox', { name: 'Multiport', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const dialog = page.getByRole('dialog', { name: 'Switch to single-port mode' });
  await multiport.uncheck();
  await save.press('Enter');
  await expect(dialog).toBeVisible();
  await page.goBack();
  await expect(dialog).toHaveCount(0);
  expect(calls).toEqual([]);
  await page.goForward();
  await expect(multiport).not.toBeChecked();
  await save.press('Enter');
  await expect(dialog).toBeVisible();
  await dialog.press('Escape');
  await expect(dialog).toHaveCount(0);
  expect(calls).toEqual([]);
});

test('backing out while checking port settings cancels a pending single-port save', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await exposePortStation(page, [['command', 'command/', { configuration: { terminator: 'A' } }]]);
  await page.goto('/');
  await openNavigationPage(page, 'Controller Settings', 'General Settings');
  const multiport = page.getByRole('checkbox', { name: 'Multiport', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const dialog = page.getByRole('dialog', { name: 'Switch to single-port mode' });
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + portPath + 'command/', async route => {
    requested.resolve(route.request());
    await release.promise;
    return route.fallback();
  }, { times: 1 });

  await multiport.uncheck();
  try {
    await save.press('Enter');
    const request = await requested.promise;
    const canceled = page.waitForEvent('requestfailed', candidate => candidate === request);
    await page.goBack();
    await canceled;
  } finally {
    release.resolve();
  }

  await expect(page.getByRole('heading', { name: 'Application Settings', exact: true })).toBeVisible();
  expect(calls).toEqual([]);
  await page.goForward();
  await expect(multiport).not.toBeChecked();
  await expect(save).toBeEnabled();
  await expect(page.getByRole('alert')).toHaveCount(0);
  await expect(dialog).toHaveCount(0);
  await save.press('Enter');
  await dialog.getByRole('button', { name: 'Switch to single-port', exact: true }).press('Enter');
  await expect.poll(() => calls.map(({ pathname, body }) => [pathname, body])).toEqual([
    [sitePath, [{ op: 'replace', path: '/configuration/multiport', value: false }]],
  ]);
});

test('switching to single-port ignores inherited Station values and radio signaling settings', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await exposePortStation(page, [
    ['command', 'command/', { configuration: {}, effective: { terminator: '#' } }],
    ['telemetry-settings', 'telemetry/settings/', { configuration: {}, effective: { duck_db: -20 } }],
    ['tx-signaling', 'tx/signaling/', { configuration: { ptt: { source: 'gpio' }, ctcss: { enabled: true } } }],
    ['announcements', 'telemetry/announcements/', { _links: { 'rpt:effective': link(effectivePath(portPath) + 'telemetry/announcements/'), item: [] } }],
  ]);
  await page.goto('/?view=configuration');
  await page.getByRole('checkbox', { name: 'Multiport', exact: true }).uncheck();
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toHaveLength(1);
  await expect(page.getByRole('dialog')).toHaveCount(0);
});

test('switching to single-port waits when saved port Station settings cannot be checked', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await exposePortStation(page, [['announcements', 'telemetry/announcements/']]);
  await page.goto('/?view=configuration');
  await page.getByRole('checkbox', { name: 'Multiport', exact: true }).uncheck();
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByRole('alert')).toContainText('Could not check saved port Station settings. Try saving again.');
  expect(calls).toEqual([]);
});

test('saving Multiport writes only the site and restores controls for the same port', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: false });
  const name = 'Fixture port';
  const card = page.getByRole('group', { name, exact: true });
  const disclosure = card.getByRole('button', { name, exact: true });
  const add = page.getByRole('button', { name: 'Add Port', exact: true });
  await page.goto('/');
  await expect(card).toHaveAttribute('data-port-id', portId);
  await expect(disclosure).toHaveCount(0);
  await expect(add).toHaveCount(0);

  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const multiport = main.getByRole('checkbox', { name: 'Multiport', exact: true });
  await expect(multiport).toBeVisible();
  await expect(multiport).not.toBeChecked();
  await multiport.check();
  expect(calls).toHaveLength(0);
  await main.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => calls).toEqual([{
    method: 'PATCH', pathname: sitePath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/multiport', value: true }],
  }]);
  await expect(page.getByText(/Desired revision.*fixture-2.*was saved/)).toBeVisible();

  await openNavigationPage(page, 'Home');
  await expect(card).toHaveAttribute('data-port-id', portId);
  await expect(disclosure).toHaveAttribute('aria-expanded', 'false');
  await expect(add).toBeVisible();
  await openHomePortActions(page, name);
  for (const action of ['Connect to', 'Settings for', 'Remove']) {
    await expect(card.getByRole('menuitem', { name: homeActionName(name, action) })).toBeVisible();
  }
  expect(calls).toHaveLength(1);
});

test('a rejected Multiport change keeps the saved single-port Home controls', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: false });
  const rejected = [];
  await page.route('**' + sitePath, async route => {
    const request = route.request();
    if (request.method() !== 'PATCH') return route.fallback();
    rejected.push(request.postDataJSON());
    return route.fulfill({ status: 422, json: { error: 'invalid_resource' } });
  });

  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const multiport = main.getByRole('checkbox', { name: 'Multiport', exact: true });
  await expect(multiport).not.toBeChecked();
  await multiport.check();
  await main.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  const rejectedNotice = page.getByRole('alert').getByText(/controller could not accept this request/);
  await expect(rejectedNotice).toBeFocused();
  await expect(multiport).toBeChecked();
  expect(rejected).toEqual([[{ op: 'replace', path: '/configuration/multiport', value: true }]]);
  expect(calls).toEqual([]);

  await main.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(homeHeading(page)).toBeFocused();
  const portCard = main.getByRole('group', { name: 'Fixture port', exact: true });
  await expect(portCard).toHaveAttribute('data-port-id', portId);
  await expect(portCard.getByRole('button', { name: 'Fixture port', exact: true })).toHaveCount(0);
  await expect(main.getByRole('button', { name: 'Add Port', exact: true })).toHaveCount(0);
});

test('saving single-port mode keeps the port visible without its management actions', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await page.goto('/?view=configuration');
  const main = page.getByRole('main');
  const multiport = main.getByRole('checkbox', { name: 'Multiport', exact: true });
  await multiport.uncheck();
  await main.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(page.getByText(/Desired revision.*fixture-2.*was saved/)).toBeVisible();
  expect(calls).toEqual([{
    method: 'PATCH', pathname: sitePath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/multiport', value: false }],
  }]);

  await main.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  const portCard = main.getByRole('group', { name: 'Fixture port', exact: true });
  await expect(portCard).toHaveAttribute('data-port-id', portId);
  await expect(portCard.getByRole('button', { name: 'Fixture port', exact: true })).toHaveCount(0);
  await expect(main.getByRole('button', { name: 'Add Port', exact: true })).toHaveCount(0);
  await expect(portCard.getByRole('button', { name: homeActionName('Fixture port', 'Connect to') })).toBeVisible();
});

test('saving the site name updates the header and title from controller readback', async ({ page }) => {
  const calls = await installAuthoring(page);
  await page.goto('/?view=configuration');
  const panel = await openConfigurationTask(page, 'General Settings', 'Site settings');
  const name = panel.getByRole('textbox', { name: 'Site display name', exact: true });
  await expect(name).toHaveValue('Fixture station');
  await expect(page).toHaveTitle('General Settings | Fixture station');

  const draftName = 'Fixture  station annex';
  const savedName = 'Fixture station annex';
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(save).toBeDisabled();
  await name.fill(draftName);
  await expect(save).toBeEnabled();
  await expect(panel.getByRole('button', { name: 'Review draft', exact: true })).toHaveCount(0);
  await expect(page.getByRole('banner')).toHaveCount(0);
  await expect(page).toHaveTitle('General Settings | Fixture station');
  expect(calls).toHaveLength(0);
  await save.press('Enter');

  await expect(name).toHaveValue(savedName);
  await expect(page.getByText(/Editing .*Fixture station annex/)).toBeVisible();
  await expect(page).toHaveTitle('General Settings | ' + savedName);
  await expect(page.getByText(/Desired revision.*fixture-2.*was saved/)).toHaveCount(1);
  expect(calls).toEqual([{
    method: 'PATCH', pathname: sitePath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/name', value: draftName }],
  }]);
  await openNavigationPage(page, 'Home');
  await expect(page).toHaveTitle('Home | ' + savedName);
  await expect(homeHeading(page)).toHaveText(savedName);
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
      : page.getByRole('main').getByRole('button', { name: 'Back', exact: true });
    await expect(name).toHaveValue('Fixture port');
    await expect(page).toHaveTitle(fromCollection
      ? 'General Settings · Controller ports | Fixture station'
      : 'General Settings | Fixture port | Fixture station');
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
    await expect(page).toHaveTitle(fromCollection
      ? 'General Settings · Controller ports | Fixture station'
      : 'General Settings | North ridge port | Fixture station');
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
  const panel = await openConfigurationTask(page, 'General Settings', 'Port settings');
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
  await page.route('**' + portPath, async route => {
    if (route.request().method() === 'GET') {
      if (holdReadback) {
        requested.resolve();
        await release.promise;
      }
    }
    await route.fallback();
  });

  await page.goto('/?view=configuration&port=' + portId);
  const panel = await openConfigurationTask(page, 'General Settings', 'Port settings');

  const name = panel.getByRole('textbox', { name: 'Port display name', exact: true });
  const draft = 'North  ridge port';
  await name.fill(draft);
  holdReadback = true;
  try {
    await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
    await requested.promise;
    await openNavigationPage(page, 'Home');
    await expect(homeHeading(page)).toBeVisible();
    await expect(page.getByText(/Desired revision.*was saved/)).toBeHidden();
  } finally {
    holdReadback = false;
    release.resolve();
  }

  await expect(page.getByRole('group', { name: 'North ridge port', exact: true })).toBeVisible();
  await openPortConfiguration(page, 'North ridge port');
  await expect(name).toHaveValue('North ridge port');
  expect(new URL(page.url()).searchParams.get('port')).toBe(portId);
  await expect(page).toHaveTitle('General Settings | North ridge port | Fixture station');
  expect(calls).toEqual([{
    method: 'PATCH', pathname: portPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/name', value: draft }],
  }]);
});

async function openSiteAudioDefaults(page, task) {
  await page.goto('/?view=configuration&task=' + task);
  return page.getByRole('main').locator('.workspace-page');
}

test('ordinary settings save uses the current ETag after an unrelated resource advances the revision', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: 'other-resource' });
  await saveAudioChange(page);

  await expect(page.getByText(/Active revision.*fixture-3/)).toBeVisible();
  await expect(page.getByRole('alert')).toHaveCount(0);
  expect(calls.map(({ body, etag }) => ({ body, etag }))).toEqual([validator(1), validator(2)].map(etag => ({
    etag, body: [{ op: 'replace', path: '/configuration/enabled', value: false }],
  })));
});

test('ordinary replacement settings also save after a revision-only conflict', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: 'other-resource', patchAudio: false });
  await saveAudioChange(page);

  await expect(page.getByText(/Active revision.*fixture-3/)).toBeVisible();
  expect(calls.map(({ method, body, etag }) => ({ method, body, etag }))).toEqual([validator(1), validator(2)].map(etag => ({
    method: 'PUT', etag, body: { configuration: { enabled: false, input_gain_db: 1 } },
  })));
});

test('ordinary settings save stops after a second revision-only conflict', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: 'twice' });
  await saveAudioChange(page);

  await expect(page.getByRole('button', { name: 'Review draft against current values' })).toBeVisible();
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).not.toBeChecked();
  expect(calls.map(({ etag }) => etag)).toEqual([validator(1), validator(2)]);
});

for (const [description, options] of [
  ['missing', { effectiveAudioStatus: () => 404 }],
  ['from an earlier revision', { staleAudioProjection: true }],
]) {
  test(`ordinary settings wait for review when the effective projection is ${description}`, async ({ page }) => {
    const calls = await installAuthoring(page, { stale: 'other-resource', ...options });
    await saveAudioChange(page);
    await expect(page.getByRole('button', { name: 'Review draft against current values' })).toBeVisible();
    await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).not.toBeChecked();
    expect(calls.map(({ etag }) => etag)).toEqual([validator(1)]);
  });
}

test('ordinary settings save preserves a same-field draft when the controller changed it', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: true });
  await openSiteAudioDefaults(page, 'rx-audio');
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await gain.fill('3.5');
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await save.click();

  await expect(page.getByRole('alert')).toContainText('The configuration changed');
  await expect(page.getByText('/configuration/input_gain_db')).toBeVisible();
  await expect(gain).toHaveValue('3.5');
  expect(calls).toHaveLength(1);
  await page.getByRole('button', { name: 'Review draft against current values' }).click();
  await expect(gain).toHaveValue('3.5');
  await save.click();

  await expect(page.getByText(/Active revision.*fixture-3/)).toBeVisible();
  expect(calls[1]).toMatchObject({ etag: validator(2),
    body: [{ op: 'replace', path: '/configuration/input_gain_db', value: 3.5 }] });
});

test('sparse patch survives stale ETag and needs deliberate review against current values', async ({ page }) => {
  const calls = await installAuthoring(page, { stale: true });
  const firstToken = '41'.repeat(16);
  const secondToken = '93'.repeat(16);
  await page.addInitScript(token => {
    Object.defineProperty(document, 'cookie', { writable: true, value: '__Host-rpt-csrf=' + token });
  }, firstToken);
  await openSiteAudioDefaults(page, 'rx-audio');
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
  await openSiteAudioDefaults(page, 'rx-audio');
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

  const panel = await openSiteAudioDefaults(page, 'rx-audio');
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
  await expect(alert.getByRole('button')).toHaveCount(0);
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
  const panel = await openSiteAudioDefaults(page, 'rx-audio');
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
  await expect(homeHeading(page)).toBeVisible();
  const panel = await openSiteAudioDefaults(page, 'rx-audio');
  await expect(panel.getByRole('checkbox', { name: 'Enable receive audio', exact: true })).not.toBeChecked();
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(calls).toHaveLength(1);
});

test('a stale save blocks another write until the current settings can be reviewed', async ({ page }) => {
  let readable = false;
  const calls = await installAuthoring(page, { stale: true, audioReadStatus: revision => revision > 1 && !readable ? 503 : undefined });
  await openSiteAudioDefaults(page, 'rx-audio');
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
  await openSiteAudioDefaults(page, 'rx-audio');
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

test('a busy save identifies a failed activation and preserves the draft', async ({ page }) => {
  await installAuthoring(page);
  let writes = 0;
  await page.route('**' + audioPath, async route => {
    if (route.request().method() !== 'PATCH') return route.fallback();
    writes++;
    return route.fulfill({ status: 409, json: { error: 'conflict' } });
  });
  await page.route('**/api/v1/health/', route => route.fulfill({ json: {
    status: { historical_activation: 'failed', active_revision: 'fixture-1',
      desired_revision: 'unapplied', storage: 'interrupted' },
  } }));
  await saveAudioChange(page);
  await expect(page.getByRole('alert')).toContainText('The last saved settings did not activate');
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).not.toBeChecked();
  expect(writes).toBe(1);
});


test('a busy save keeps the original conflict if activation health is unavailable', async ({ page }) => {
  await installAuthoring(page);
  await page.route('**' + audioPath, route => route.request().method() === 'PATCH'
    ? route.fulfill({ status: 409, json: { error: 'conflict' } }) : route.fallback());
  await page.route('**/api/v1/health/', route => route.fulfill({ status: 503, json: { error: 'unavailable' } }));
  await saveAudioChange(page);
  await expect(page.getByRole('alert')).toContainText('The controller is busy or the active configuration changed.');
  await expect(page.getByRole('checkbox', { name: 'Enable receive audio' })).not.toBeChecked();
});

test('leaving a busy settings editor cancels its pending health check', async ({ page }) => {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  await installAuthoring(page, { configuredPort: true });
  await page.route('**' + audioPath, route => route.request().method() === 'PATCH'
    ? route.fulfill({ status: 409, json: { error: 'conflict' } }) : route.fallback());
  await page.route('**/api/v1/health/', async route => {
    started.resolve(route.request());
    await release.promise;
    return route.abort();
  });
  try {
    await saveAudioChange(page);
    const pending = await started.promise;
    const canceled = page.waitForEvent('requestfailed', request => request === pending);
    await openPortConfiguration(page, 'Fixture port');
    await canceled;
    await expect(page.getByRole('heading', { name: 'Port settings', exact: true })).toBeVisible();
    await expect(page.getByRole('alert')).toHaveCount(0);
  } finally {
    release.resolve();
  }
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

test('a saved settings change without an activation receipt still loads its current values', async ({ page }) => {
  const calls = await installAuthoring(page, { audioNoContent: true });
  const reads = [];
  page.on('request', request => {
    if (request.method() === 'GET') reads.push(new URL(request.url()).pathname);
  });
  await saveAudioChange(page);
  const enable = page.getByRole('checkbox', { name: 'Enable receive audio', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect.poll(() => reads.filter(path => path === audioPath).length).toBeGreaterThan(1);
  await expect(enable).toBeEnabled();
  await expect(enable).not.toBeChecked();
  await expect(save).toBeDisabled();
  await expect(page.getByText('Activation pending.', { exact: true })).toHaveCount(0);
  expect(reads).not.toContain(changesPath);
  expect(calls).toEqual([{
    method: 'PATCH', pathname: audioPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/enabled', value: false }],
  }]);
});

test('port Settings reads general metadata when a fresh port no longer advertises its requested editor', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true });
  let portReads = 0;
  const interfaceReads = [];
  page.on('request', request => {
    if (new URL(request.url()).pathname === interfacePath) interfaceReads.push(request.url());
  });
  await page.route('**' + portPath, route => {
    if (route.request().method() !== 'GET' || ++portReads === 1) return route.fallback();
    return route.fulfill({ headers: { ETag: validator(1) }, json: {
      id: portId, key: 'fixture-port', configuration: { name: 'Fixture port', inherit_from: 'site' },
      meta: { configuration_revision: 'fixture-1' },
      _links: { self: link(portPath), profile: link(profilePath('port')),
        'rpt:effective': link(effectivePort), 'rpt:status': link(portStatusPath) },
    } });
  });
  await page.goto('/?view=configuration&task=interface&port=' + portId);
  const panel = page.getByRole('main');
  await expect(panel.getByRole('textbox', { name: 'Port display name', exact: true })).toHaveValue('Fixture port');
  await expect(panel.getByRole('heading', { name: 'Port settings', exact: true })).toBeVisible();
  expect(portReads).toBeGreaterThan(1);
  expect(interfaceReads).toEqual([]);
  expect(calls).toHaveLength(0);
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
  const invalidName = summary.getByRole('button', { name: 'Port display name', exact: true });
  const target = await invalidName.boundingBox();
  expect(target.width).toBeGreaterThanOrEqual(44);
  expect(target.height).toBeGreaterThanOrEqual(44);
  await invalidName.focus();
  await expect(invalidName).toBeInViewport({ ratio: 1 });
  const spoken = await summary.evaluate(async element => {
    const { readStructure } = await import('/test/browser/reader.js');
    return readStructure(element);
  });
  expect(spoken.some(phrase => /port display name.*button|button.*port display name/i.test(phrase))).toBe(true);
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
  await openHomePortActions(page, 'Two meter repeater');
  await port.getByRole('menuitem', { name: homeActionName('Two meter repeater', 'Remove') }).click();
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
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(homeHeading(page)).toBeFocused();
  expect(calls[1]).toMatchObject({ method: 'DELETE', pathname: portPath, etag: '"fixture-2"' });
});

test('the Ports sidebar preserves the return path for manual Add and nested port settings', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await page.goto('/');
  await openNavigationPage(page, 'Controller Settings');
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  const ports = categories.getByRole('button', { name: 'Ports', exact: true });
  await ports.press('Enter');
  const add = categories.getByRole('button', { name: 'Add Port', exact: true });
  await add.press('Enter');
  const manual = page.getByRole('dialog', { name: 'Add Port', exact: true });
  await expect(manual.getByRole('textbox', { name: 'Key', exact: true })).toBeVisible();
  await page.goBack();
  await expect(manual).toHaveCount(0);
  await expect(add).toBeFocused();

  const entry = categories.getByRole('button', { name: 'Fixture port', exact: true });
  await entry.press('Enter');
  const main = page.getByRole('main');
  const title = main.getByRole('heading', { level: 1 });
  await expect(title).toHaveText('General Settings');
  await selectPortSetting(page, 'Interface');
  await expect(title).toHaveText('Radio · Interface');
  const back = main.getByRole('button', { name: 'Back', exact: true });
  await back.press('Enter');
  await expect(title).toHaveText('General Settings');
  await expect(categories.getByRole('button', { name: 'Interface', exact: true })).toBeFocused();
  await back.press('Enter');
  await expect(title).toHaveText('Application Settings');
  await expect(entry).toBeFocused();
  expect(calls).toEqual([]);
});

test('Back to Settings focuses the category disclosure when the invoking port was removed', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, multiport: true });
  await page.goto('/');
  await openNavigationPage(page, 'Controller Settings');
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  await categories.getByRole('button', { name: 'Ports', exact: true }).press('Enter');
  const entry = categories.getByRole('button', { name: 'Fixture port', exact: true });
  await entry.press('Enter');
  const back = page.getByRole('main').getByRole('button', { name: 'Back', exact: true });
  await expect(page.getByRole('heading', { level: 1, name: 'General Settings' })).toBeVisible();
  await back.press('Enter');
  await expect(entry).toBeFocused();
  await back.press('Enter');

  const card = await openHomePortActions(page, 'Fixture port');
  await card.getByRole('menuitem', { name: homeActionName('Fixture port', 'Remove') }).press('Enter');
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('button', { name: 'Remove resource', exact: true }).press('Enter');
  await dialog.getByRole('button', { name: 'Confirm resource removal', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(card).toHaveCount(0);
  expect(calls.map(({ method, pathname }) => [method, pathname])).toEqual([['DELETE', portPath]]);

  await page.goBack();
  await expect(page.getByRole('heading', { level: 1, name: 'Application Settings' })).toBeVisible();
  await expect(page.locator('summary').filter({ hasText: /^Settings categories$/ })).toBeFocused();
  await expect(entry).toHaveCount(0);
});

test('an advertised commissioning collection without POST leaves manual port creation available', async ({ page }) => {
  const calls = await installAuthoring(page);
  const discovery = mount + '/commissioning/';
  await page.route('**' + mount + '/', route => route.fulfill({ json: { _links: {
    'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), 'rpt:commissioning': link(discovery),
    describedby: link('openapi.json'),
  } } }));
  await page.route('**' + discovery, route => route.fulfill({ json: {
    interfaces: [], _links: { self: link(discovery) },
  } }));
  await page.goto('/');
  await page.getByRole('button', { name: 'Add Port', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('textbox', { name: 'Key', exact: true })).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Create member' })).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'Identify the port' })).toHaveCount(0);
  expect(calls).toEqual([]);
});

test('Add Port reports a roster read failure before showing any writable fields', async ({ page }) => {
  const calls = await installAuthoring(page);
  await page.goto('/');
  const add = page.getByRole('button', { name: 'Add Port', exact: true });
  await expect(add).toBeEnabled();
  await page.route('**' + portsPath, route => route.fulfill({ status: 500, json: {} }));
  await add.click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('alert')).toContainText('The controller request failed.');
  await expect(dialog.getByRole('button', { name: 'Create member', exact: true })).toHaveCount(0);
  expect(calls).toEqual([]);
});

test('refreshing the roster after port creation never replays the accepted write', async ({ page }) => {
  const calls = await installAuthoring(page);
  let rosterAvailable = false;
  await page.route('**' + portsPath, route => {
    if (route.request().method() === 'GET' && calls.some(call => call.method === 'POST') && !rosterAvailable) {
      return route.fulfill({ status: 503, contentType: 'application/hal+json', json: { error: 'unavailable' } });
    }
    return route.fallback();
  });
  await page.goto('/');
  const add = page.getByRole('button', { name: 'Add Port', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add port', exact: true });
  await dialog.getByRole('textbox', { name: 'Key', exact: true }).fill('two-meters');
  await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Two meter repeater');
  await dialog.getByRole('button', { name: 'Create member', exact: true }).press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The controller request failed.');
  await expect(dialog.getByRole('button', { name: 'Create member', exact: true })).toHaveCount(0);
  expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
    body: { key: 'two-meters', configuration: { name: 'Two meter repeater', inherit_from: 'site' } } }]);

  rosterAvailable = true;
  await dialog.getByRole('button', { name: 'Read current settings', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole('group', { name: 'Two meter repeater', exact: true })).toBeVisible();
  await expect(add).toBeFocused();
  expect(calls).toHaveLength(1);
});

test('setup creates the single real port only after validated input and keeps its panel open', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false });
  await page.goto('/');
  const home = homeHeading(page);
  const setup = page.getByRole('button', { name: 'Set Up Port', exact: true });
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  await expect(setup).toBeVisible();
  await expect(page.getByRole('button', { name: 'Add Port', exact: true })).toHaveCount(0);
  // Keep the chosen console locale when preferred languages become unavailable to the editor.
  await page.evaluate(() => { Object.defineProperty(navigator, 'languages', { value: undefined }); });

  await setup.click();
  await expect(dialog).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(setup).toBeFocused();
  expect(calls).toHaveLength(0);

  await setup.press('Enter');
  await expect(dialog.getByRole('textbox', { name: 'Callsign', exact: true })).toBeFocused();
  await expect(dialog.getByRole('checkbox', { name: 'Port Enabled', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('group', { name: 'Port settings', exact: true })).toBeVisible();
  const id = dialog.getByRole('textbox', { name: 'Port ID', exact: true });
  await expect(id).toHaveAccessibleDescription(/internal identifier/i);
  const language = dialog.getByRole('combobox', { name: 'Language', exact: true });
  await expect(language.locator('option:checked')).toHaveText('Use site language');
  const frenchCanada = await page.evaluate(() =>
    new Intl.DisplayNames(undefined, { type: 'language', languageDisplay: 'standard' }).of('fr-CA'));
  await language.selectOption({ label: frenchCanada });
  await language.selectOption({ label: 'Use site language' });
  await id.fill('single');
  const name = dialog.getByRole('textbox', { name: 'Port display name', exact: true });
  const create = dialog.getByRole('button', { name: 'Create port', exact: true });
  await create.click();
  await expect(name).toHaveAttribute('aria-invalid', 'true');
  expect(calls).toHaveLength(0);
  await name.fill('Single repeater');
  await create.click();

  await expect(dialog).toHaveCount(0);
  await expect(home).toBeFocused();
  await expect(setup).toHaveCount(0);
  expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
    body: { key: 'single', configuration: { name: 'Single repeater', inherit_from: 'site', enabled: true } } }]);
  const card = page.getByRole('group', { name: 'Single repeater', exact: true });
  await expect(card.getByRole('region', { name: /Single repeater.*front panel/i })).toBeVisible();
  await expect(card.getByRole('button', { name: 'Single repeater', exact: true })).toHaveCount(0);
  await expect(card.getByRole('button', { name: homeActionName('Single repeater', 'Connect to') })).toBeVisible();
  await expect(card.getByRole('button', { name: homeActionName('Single repeater', 'Settings for', 'Remove') })).toHaveCount(0);
});

test('first port setup can skip a service and advance past an already saved account without creating it twice', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['allstarlink', 'echolink', 'phone-patch'] });
  await page.goto('/');
  await page.getByRole('button', { name: 'Set Up Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  await dialog.getByLabel('Callsign', { exact: true }).fill('N0CALL/R');
  await dialog.getByRole('textbox', { name: 'Port ID', exact: true }).fill('single');
  await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Single repeater');
  await dialog.getByRole('button', { name: 'Create port', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await expect(dialog.getByRole('heading', { name: 'AllStarLink', exact: true })).toBeFocused();
  await expect(dialog.getByLabel('Callsign', { exact: true })).toHaveValue('N0CALL/R');
  await expect(dialog.getByLabel('Node number', { exact: true })).toHaveValue('');
  await dialog.getByRole('button', { name: 'Skip', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'EchoLink', exact: true })).toBeFocused();
  await dialog.getByLabel('Node number', { exact: true }).fill('123458');
  await dialog.getByLabel('Callsign', { exact: true }).fill('N0CALL-R');
  await dialog.getByLabel('Password', { exact: true }).fill('fixture-echo-secret');
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toBeFocused();
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'EchoLink', exact: true })).toBeFocused();
  await expect(dialog.getByLabel('Password', { exact: true })).toHaveCount(0);
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toBeFocused();
  await dialog.getByRole('button', { name: 'Skip remaining services', exact: true }).click();
  await expect(dialog.getByText('Registered', { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ method, pathname, etag }) => [method, pathname, etag])).toEqual([
    ['POST', portsPath, validator(1)], ['POST', protocolsPath + 'echolink/', validator(2)],
  ]);
  expect(calls[1].body.configuration).toMatchObject({ callsign: 'N0CALL-R', node_number: 123458,
    credentials: { password: 'fixture-echo-secret' } });
});

test('first port setup can skip all optional services without creating an account', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['allstarlink', 'echolink', 'phone-patch'] });
  await page.goto('/');
  await page.getByRole('button', { name: 'Set Up Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  await dialog.getByLabel('Port ID', { exact: true }).fill('single');
  await dialog.getByLabel('Port display name', { exact: true }).fill('Single repeater');
  await dialog.getByRole('button', { name: 'Create port', exact: true }).click();
  await dialog.getByRole('button', { name: 'Skip remaining services', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('first port setup waits for advertised activation before opening account editors', async ({ page }) => {
  let active = false;
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['phone-patch'], changes: revision => ({
    status: { active_revision: active ? 'fixture-' + revision : 'fixture-1', desired_revision: 'fixture-' + revision,
      storage: 'ready', historical_activation: active ? 'confirmed' : 'pending' },
  }) });
  await page.goto('/');
  await page.getByRole('button', { name: 'Set Up Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  await dialog.getByLabel('Port ID', { exact: true }).fill('single');
  await dialog.getByLabel('Port display name', { exact: true }).fill('Single repeater');
  await dialog.getByRole('button', { name: 'Create port', exact: true }).click();
  await expect(dialog.getByText('Activation pending.')).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toHaveCount(0);
  active = true;
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toBeFocused();
  await dialog.getByRole('button', { name: 'Skip remaining services', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('first port setup reads an uncertain account write before offering another create', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['phone-patch'], uncertainSetupService: 'phone-patch' });
  await page.goto('/');
  await page.getByRole('button', { name: 'Set Up Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  await dialog.getByLabel('Port ID', { exact: true }).fill('single');
  await dialog.getByLabel('Port display name', { exact: true }).fill('Single repeater');
  await dialog.getByRole('button', { name: 'Create port', exact: true }).click();
  await dialog.getByLabel('Server', { exact: true }).fill('sip.example.invalid');
  await dialog.getByLabel('Username', { exact: true }).fill('test-operator');
  await dialog.getByLabel('Password', { exact: true }).fill('fixture-phone-secret');
  const protocol = dialog.getByLabel('Protocol', { exact: true });
  const port = dialog.getByLabel('Port', { exact: true });
  await expect(port).toHaveValue('5060');
  await protocol.selectOption({ label: 'Iax2' });
  await expect(port).toHaveValue('4569');
  await port.fill('4568');
  await protocol.selectOption({ label: 'SIP' });
  await expect(port).toHaveValue('4568');
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await next.click();
  await expect(dialog.getByText('An account is already configured for this port.')).toBeVisible();
  await expect(dialog.getByLabel('Password', { exact: true })).toHaveCount(0);
  await next.click();
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath, protocolsPath + 'phone-patch/']);
});

async function createSetupFixturePort(page) {
  await page.goto('/');
  await page.getByRole('button', { name: 'Set Up Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  await dialog.getByLabel('Port ID', { exact: true }).fill('single');
  await dialog.getByLabel('Port display name', { exact: true }).fill('Single repeater');
  await dialog.getByRole('button', { name: 'Create port', exact: true }).click();
  return dialog;
}

async function fillSetupEchoLink(dialog) {
  await dialog.getByLabel('Node number', { exact: true }).fill('123458');
  await dialog.getByLabel('Callsign', { exact: true }).fill('N0CALL-R');
  await dialog.getByLabel('Password', { exact: true }).fill('fixture-echo-secret');
}

test('optional service discovery and its collection can be retried after a read failure', async ({ page }) => {
  let discovery = 503;
  let collection = 503;
  const path = protocolsPath + 'echolink/';
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['echolink'],
    beforeServiceRead: url => url === protocolsPath ? discovery : url === path ? collection : undefined });
  const dialog = await createSetupFixturePort(page);
  const retry = dialog.getByRole('button', { name: 'Check again', exact: true });
  await expect(retry).toBeVisible();
  discovery = 0;
  await retry.click();
  await expect(dialog.getByRole('heading', { name: 'EchoLink', exact: true })).toBeFocused();
  await expect(retry).toBeVisible();
  collection = 0;
  await retry.click();
  await expect(dialog.getByLabel('Node number', { exact: true })).toBeVisible();
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('an ambiguous optional account roster must be checked before another write', async ({ page }) => {
  let roster = 'normal';
  let readFailure = 0;
  let rejected = 422;
  const path = protocolsPath + 'echolink/';
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['echolink'],
    beforeServiceRead: url => url === path && readFailure,
    serviceCollection: (_, collection) => {
      if (roster === 'unknown') return { _links: { ...collection._links, item: undefined } };
      if (roster === 'empty') return { _links: collection._links };
      return collection;
    },
    serviceWriteStatus: () => rejected });
  const dialog = await createSetupFixturePort(page);
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  const retry = dialog.getByRole('button', { name: 'Check again', exact: true });
  await fillSetupEchoLink(dialog);
  await next.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(retry).toHaveCount(0);
  rejected = 503;
  await fillSetupEchoLink(dialog);
  await next.click();
  await expect.poll(() => calls.length).toBe(3);
  await expect(next).toBeEnabled();
  await expect(retry).toHaveCount(0);
  roster = 'unknown';
  await fillSetupEchoLink(dialog);
  await next.click();
  await expect(dialog.getByRole('alert')).toHaveText(/could not confirm the account settings/);
  await expect(next).toHaveCount(0);
  roster = 'empty';
  await retry.click();
  await fillSetupEchoLink(dialog);
  readFailure = 503;
  await next.click();
  await expect(dialog.getByRole('alert')).toHaveText(/could not confirm the account settings/);
  await expect(next).toHaveCount(0);
  readFailure = 0;
  await retry.click();
  await expect(next).toBeEnabled();
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath, path, path, path, path]);
});

for (const [caseName, status, expected] of [
  ['pending', { registered: false, state: 'retrying' }, 'Registration pending'],
  ['unregistered', { registered: false, state: 'stopped' }, 'Not registered'],
  ['unknown', {}, 'Account settings saved for this port.'],
  ['unavailable', { registered: true, available: false }, 'Account settings saved for this port.'],
  ['stale', { registered: true, fresh: false }, 'Account settings saved for this port.'],
]) {
  test(`optional service summary reports ${caseName} registration for the saved account`, async ({ page }) => {
    await installAuthoring(page, { multiport: false, setupServices: ['echolink'], serviceRegistration: () => status,
      serviceReceipt: receipt => caseName === 'pending' ? { ...receipt, _links: { ...receipt._links, self: undefined } }
        : caseName === 'unknown' ? { ...receipt, created: undefined } : receipt });
    const dialog = await createSetupFixturePort(page);
    await fillSetupEchoLink(dialog);
    await dialog.getByRole('button', { name: 'Next', exact: true }).click();
    const summary = dialog.getByRole('list').filter({ hasText: 'EchoLink' });
    await expect(summary).toHaveAttribute('aria-busy', 'false');
    await expect(summary.getByText(expected, { exact: true })).toBeVisible();
  });
}

test('optional setup only trusts registration from the account named in the save receipt', async ({ page }) => {
  await installAuthoring(page, { multiport: false, setupServices: ['echolink'], serviceCreateLocation: true,
    serviceCollection: (service, collection, path) => ({ ...collection, _links: { ...collection._links,
      item: collection.configuration.members.length ? [link(path + replacementSetupAccountId + '/')] : [] } }) });
  const dialog = await createSetupFixturePort(page);
  await fillSetupEchoLink(dialog);
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  const summary = dialog.getByRole('list').filter({ hasText: 'EchoLink' });
  await expect(summary).toHaveAttribute('aria-busy', 'false');
  await expect(summary.getByText('Account settings saved for this port.', { exact: true })).toBeVisible();
});

test('optional setup recognizes an existing account without asking for its credentials', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['echolink'],
    serviceCollection: (_, collection) => ({ ...collection, configuration: { members: [setupAccountId] } }) });
  const dialog = await createSetupFixturePort(page);
  await expect(dialog.getByText('An account is already configured for this port.')).toBeVisible();
  await expect(dialog.getByLabel('Password', { exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByText('Configured', { exact: true })).toBeVisible();
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('optional setup closes after saving a port without a writable service', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['echolink'], serviceWritable: false });
  const dialog = await createSetupFixturePort(page);
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('optional account recovery dismisses the setup when the operator session expires', async ({ page }) => {
  let accepted = false;
  let startRead;
  let finishRead;
  const reading = new Promise(resolve => { startRead = resolve; });
  const finish = new Promise(resolve => { finishRead = resolve; });
  const path = protocolsPath + 'echolink/';
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['echolink'],
    beforeServiceRead: async url => {
      if (accepted && url === path) {
        startRead();
        await finish;
        return 503;
      }
    },
    serviceWriteStatus: () => { accepted = true; return 503; } });
  const dialog = await createSetupFixturePort(page);
  await fillSetupEchoLink(dialog);
  try {
    await dialog.getByRole('button', { name: 'Next', exact: true }).click();
    await reading;
    await dialog.getByRole('button', { name: 'Close', exact: true }).click();
    await expect(dialog).toBeVisible();
    await page.route('**' + portStatusPath, route => route.fulfill({ status: 401, json: { error: 'unauthorized' } }));
    await page.evaluate(id => {
      history.pushState(null, '', '?view=configuration&port=' + id);
      window.dispatchEvent(new PopStateEvent('popstate'));
    }, portId);
    await expect(dialog).toHaveCount(0);
  } finally {
    finishRead();
  }
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath, path]);
});

test('optional PhonePatch setup respects a schema with no configurable protocol or port', async ({ page }) => {
  await installAuthoring(page, { multiport: false, setupServices: ['phone-patch'],
    serviceSchema: (_, schema) => ({ ...schema, properties: { configuration: object({ provider: object({
      server: { type: 'string' }, username: { type: 'string' },
    }) }) } }) });
  const dialog = await createSetupFixturePort(page);
  await expect(dialog.getByLabel('Server', { exact: true })).toBeVisible();
  await expect(dialog.getByLabel('Username', { exact: true })).toBeVisible();
  await expect(dialog.getByLabel('Protocol', { exact: true })).toHaveCount(0);
  await expect(dialog.getByLabel('Port', { exact: true })).toHaveCount(0);
});

test('optional PhonePatch setup uses the only advertised protocol and its registered port', async ({ page }) => {
  await installAuthoring(page, { multiport: false, setupServices: ['phone-patch'],
    serviceSchema: (_, schema) => ({ ...schema, properties: { configuration: object({ provider: object({
      protocol: { type: 'string', enum: ['iax2'] }, port: { type: 'integer' }, server: { type: 'string' },
      username: { type: 'string' },
    }) }) } }) });
  const dialog = await createSetupFixturePort(page);
  await expect(dialog.getByLabel('Protocol', { exact: true }).locator('option:checked')).toHaveText('Iax2');
  await expect(dialog.getByLabel('Port', { exact: true })).toHaveValue('4569');
});

test('optional PhonePatch setup asks for a port when a provider supplies no default', async ({ page }) => {
  await installAuthoring(page, { multiport: false, setupServices: ['phone-patch'],
    serviceSchema: (_, schema) => ({ ...schema, properties: { configuration: object({ provider: object({
      protocol: { type: 'string', enum: ['sip', 'custom'] }, port: { type: 'integer' }, server: { type: 'string' },
      username: { type: 'string' },
    }) }) } }) });
  const dialog = await createSetupFixturePort(page);
  const protocol = dialog.getByLabel('Protocol', { exact: true });
  const port = dialog.getByLabel('Port', { exact: true });
  await expect(port).toHaveValue('5060');
  await protocol.selectOption(await protocol.getByRole('option', { name: /^custom$/i }).getAttribute('value'));
  await expect(port).toHaveValue('');
  await expect(port).toHaveAttribute('required', '');
  await protocol.selectOption({ label: 'SIP' });
  await expect(port).toHaveValue('5060');
});

test('optional account setup tolerates schemas without an account-field inventory', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['allstarlink'],
    serviceSchema: (_, schema) => ({ ...schema, properties: { configuration: { type: 'object' } } }) });
  const dialog = await createSetupFixturePort(page);
  await expect(dialog.getByRole('heading', { name: 'AllStarLink', exact: true })).toBeFocused();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeVisible();
  await expect(dialog.getByLabel('Callsign', { exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Skip', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('first port setup removes credential inputs after a denied write and when revisited', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['allstarlink', 'phone-patch'],
    deniedSetupService: 'phone-patch' });
  const dialog = await createSetupFixturePort(page);
  const skip = dialog.getByRole('button', { name: 'Skip', exact: true });
  await expect(dialog.getByRole('heading', { name: 'AllStarLink', exact: true })).toBeFocused();
  await skip.click();
  await dialog.getByLabel('Server', { exact: true }).fill('sip.example.invalid');
  await dialog.getByLabel('Username', { exact: true }).fill('test-operator');
  await dialog.getByLabel('Password', { exact: true }).fill('fixture-phone-secret');
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByText('The controller denied this request.')).toBeVisible();
  await expect(dialog.getByLabel('Password', { exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  await skip.click();
  await expect(dialog.getByText('The controller denied this request.')).toBeVisible();
  await expect(dialog.getByLabel('Password', { exact: true })).toHaveCount(0);
  await skip.click();
  await expect(dialog).toHaveCount(0);
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath, protocolsPath + 'phone-patch/']);
});

test('first port setup reconciles a committed save with a malformed success response', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, setupServices: ['echolink'], malformedSetupService: 'echolink' });
  const dialog = await createSetupFixturePort(page);
  await dialog.getByLabel('Node number', { exact: true }).fill('123458');
  await dialog.getByLabel('Callsign', { exact: true }).fill('N0CALL-R');
  await dialog.getByLabel('Password', { exact: true }).fill('fixture-echo-secret');
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await next.click();
  await expect(dialog.getByText('An account is already configured for this port.')).toBeVisible();
  await expect(dialog.getByLabel('Password', { exact: true })).toHaveCount(0);
  await next.click();
  await expect(dialog.getByText('Configured', { exact: true })).toBeVisible();
  await expect(dialog.getByText('Registered', { exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath, protocolsPath + 'echolink/']);
});

for (const mismatch of ['the collection', 'the member representation']) {
  test(`first port setup ignores replacement account registration when ${mismatch} disagrees with the receipt`, async ({ page }) => {
    let replaced = false;
    await installAuthoring(page, { multiport: false, setupServices: ['echolink', 'phone-patch'],
      replaceSetupService: service => replaced && service === 'echolink' && mismatch === 'the collection' });
    const member = protocolsPath + 'echolink/' + setupAccountId + '/';
    let statusReads = 0;
    await page.route('**' + member, route => replaced && mismatch === 'the member representation'
      ? route.fulfill({ json: { id: replacementSetupAccountId, _links: { 'rpt:status': link(member + 'status/') } } })
      : route.fallback());
    page.on('request', request => { if (new URL(request.url()).pathname === member + 'status/') statusReads++; });
    const dialog = await createSetupFixturePort(page);
    await dialog.getByLabel('Node number', { exact: true }).fill('123458');
    await dialog.getByLabel('Callsign', { exact: true }).fill('N0CALL-R');
    await dialog.getByLabel('Password', { exact: true }).fill('fixture-echo-secret');
    await dialog.getByRole('button', { name: 'Next', exact: true }).click();
    await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toBeFocused();
    replaced = true;
    await dialog.getByRole('button', { name: 'Skip remaining services', exact: true }).click();
    const status = dialog.getByRole('list').filter({ hasText: 'EchoLink' });
    await expect(status).toHaveAttribute('aria-busy', 'false');
    await expect(status.getByText('Registered', { exact: true })).toHaveCount(0);
    expect(statusReads).toBe(0);
    await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  });
}

test('Add Port offers another port with a fresh form after optional setup', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: true, setupServices: ['phone-patch'] });
  await page.goto('/');
  await page.getByRole('button', { name: 'Add Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Add port', exact: true });
  const key = dialog.getByLabel('Key', { exact: true });
  await key.fill('first');
  await dialog.getByLabel('Port display name', { exact: true }).fill('First repeater');
  await dialog.getByRole('button', { name: 'Create member', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toBeFocused();
  await dialog.getByRole('button', { name: 'Skip remaining services', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Finish', exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Set up another port', exact: true }).click();
  await expect(key).toHaveValue('');
  expect(calls.map(({ pathname }) => pathname)).toEqual([portsPath]);
});

test('Add Port closes after saving a disabled port even when services are advertised', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: true, setupServices: ['phone-patch'], changes: revision => ({
    status: { active_revision: 'fixture-' + revision, desired_revision: 'fixture-' + revision,
      storage: 'ready', historical_activation: 'confirmed' },
  }) });
  await page.goto('/');
  await page.getByRole('button', { name: 'Add Port', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Add port', exact: true });
  await dialog.getByLabel('Key', { exact: true }).fill('later');
  await dialog.getByLabel('Port display name', { exact: true }).fill('Set up later');
  const enabled = dialog.getByRole('checkbox', { name: 'Port Enabled', exact: true });
  await enabled.check();
  await enabled.uncheck();
  await dialog.getByRole('button', { name: 'Create member', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls).toHaveLength(1);
  expect(calls[0].body.configuration.enabled).toBe(false);
});

test('an accepted new port can refresh after a failed roster read without submitting again', async ({ page }) => {
  const calls = await installAuthoring(page);
  let rosterAvailable = true;
  await page.route('**' + portsPath, route => {
    const method = route.request().method();
    if (method === 'POST') rosterAvailable = false;
    if (!rosterAvailable && method === 'GET') {
      return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    }
    return route.fallback();
  });
  await page.goto('/');
  const add = page.getByRole('button', { name: 'Add Port', exact: true });
  await add.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add port', exact: true });
  await dialog.getByRole('textbox', { name: 'Key', exact: true }).fill('annex');
  await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Annex repeater');
  await dialog.getByRole('button', { name: 'Create member', exact: true }).press('Enter');
  const read = dialog.getByRole('button', { name: 'Read current settings', exact: true });
  await expect(read).toBeVisible();
  expect(calls.map(({ method }) => method)).toEqual(['POST']);
  rosterAvailable = true;
  await read.press('Enter');
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole('group', { name: 'Annex repeater', exact: true })).toBeVisible();
  await expect(add).toBeFocused();
  expect(calls.map(({ method }) => method)).toEqual(['POST']);
});

test('the collapsed port keeps its full accessible name at 320 pixels with enlarged text', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await installAuthoring(page);
  await page.goto('/');
  await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
  await page.getByRole('button', { name: 'Add Port', exact: true }).click();
  await page.getByRole('textbox', { name: 'Key', exact: true }).fill('two meters');
  const name = 'Repeater'.repeat(12);
  await page.getByRole('textbox', { name: 'Port display name', exact: true }).fill(name);
  await page.getByRole('button', { name: 'Create member', exact: true }).click();
  const member = page.getByRole('button', { name, exact: true });
  await expect(member).toHaveAttribute('aria-expanded', 'false');
  expect(await member.evaluate(element => ({
    viewport: window.innerWidth,
    pageOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    nameFits: element.getBoundingClientRect().right <= window.innerWidth,
  }))).toEqual({ viewport: 320, pageOverflow: 0, nameFits: true });
});

test('a concurrently removed settings target leaves the rejected draft available for inspection', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, removePortOnInterfaceSave: true });
  await page.goto('/?view=configuration&port=' + portId);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const type = panel.getByRole('combobox', { name: /Value type for.*Clip LED pin/ });
  await type.selectOption('string');
  const pin = panel.getByRole('textbox', { name: 'Clip LED pin', exact: true });
  await pin.fill('004');
  await panel.getByRole('button', { name: 'Save', exact: true }).click();

  const missing = panel.getByRole('alert').getByText('This resource is no longer available.', { exact: true });
  await expect(missing).toBeFocused();
  await expect(pin).toHaveValue('004');
  await expect(page.getByRole('button', { name: 'Sign in', exact: true })).toHaveCount(0);
  await expect(page.getByRole('main').getByRole('button', { name: 'Back', exact: true })).toBeEnabled();
  await expect(page.getByText(/Settings saved\.|Desired revision.*was saved/)).toHaveCount(0);

  await panel.getByRole('button', { name: 'Discard draft', exact: true }).click();
  await expect(missing).toHaveCount(0);
  await expect(type).toHaveValue('null');
  expect(calls).toEqual([{
    method: 'PATCH', pathname: interfacePath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/gpio/clip_led_pin', value: '004' }],
  }]);
});

test('Interface edits output assignments in TX Audio and shares actions with hardware', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, interfaceTxAssignments: true });
  await page.goto('/?view=configuration&port=' + portId);
  const tx = await openConfigurationTask(page, 'Radio & Audio', 'TX audio');
  const assignments = { name: /^Output [AB] assignment$/ };
  await expect(tx.getByRole('table', { name: 'Audio processing chain', exact: true })).toBeVisible();
  await expect(tx.getByRole('combobox', assignments)).toHaveCount(0);

  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const outputA = panel.getByRole('combobox', { name: 'Output A assignment', exact: true });
  const outputB = panel.getByRole('combobox', { name: 'Output B assignment', exact: true });
  const input = panel.getByRole('spinbutton', { name: 'Input gain (dB)', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  const discard = panel.getByRole('button', { name: 'Discard draft', exact: true });
  const reset = panel.getByRole('button', { name: 'Reset to Defaults', exact: true });
  await expect(panel.getByText('Inputs', { exact: true })).toBeVisible();
  await expect(panel.getByText('Outputs', { exact: true })).toBeVisible();
  await expect(panel.getByRole('heading', { name: 'Output assignments', exact: true })).toBeVisible();
  await expect(panel.getByRole('spinbutton', { name: 'Output a gain (dB)', exact: true })).toHaveValue('-2');
  await expect(input).toHaveValue('3');
  for (const action of [save, discard, reset]) await expect(action).toHaveCount(1);
  for (const output of [outputA, outputB]) {
    await expect(output.getByRole('option')).toHaveText(['Disabled', 'Speech voice', 'Tone', 'Composite', 'Auxiliary voice']);
  }
  await expect(save).toBeDisabled();

  await outputA.selectOption({ label: 'Auxiliary voice' });
  await outputB.selectOption({ label: 'Speech voice' });
  await input.fill('-7');
  await discard.press('Enter');
  await expect(outputA.locator('option:checked')).toHaveText('Composite');
  await expect(outputB.locator('option:checked')).toHaveText('Tone');
  await expect(input).toHaveValue('3');
  await expect(save).toBeDisabled();
  expect(calls).toHaveLength(0);

  await outputA.selectOption({ label: 'Auxiliary voice' });
  await save.press('Enter');
  await expect(panel.getByText(/Active revision.*fixture-2/).first()).toBeVisible();
  await expect(save).toBeDisabled();
  expect(calls).toEqual([{
    method: 'PATCH', pathname: txAudioPath, etag: validator(1), csrf: undefined,
    body: [{ op: 'replace', path: '/configuration/output_a_assignment', value: 'auxiliary_voice' }],
  }]);
  await expect(outputA.locator('option:checked')).toHaveText('Auxiliary voice');

  await input.fill('-7');
  await outputB.selectOption({ label: 'Composite' });
  await save.press('Enter');
  await expect(panel.getByText(/Active revision.*fixture-4/).first()).toBeVisible();
  await expect(save).toBeDisabled();
  expect(calls.map(call => call.etag)).toEqual([validator(1), validator(2), validator(3)]);
  expect(calls.slice(1)).toEqual(expect.arrayContaining([
    expect.objectContaining({ method: 'PATCH', pathname: interfacePath,
      body: [{ op: 'replace', path: '/configuration/audio/input_gain_db', value: -7 }] }),
    expect.objectContaining({ method: 'PATCH', pathname: txAudioPath,
      body: [{ op: 'replace', path: '/configuration/output_b_assignment', value: 'composite' }] }),
  ]));
  await expect(input).toHaveValue('-7');
  await expect(outputB.locator('option:checked')).toHaveText('Composite');

  await openNavigationPage(page, 'Home');
  const siteTx = await openSiteAudioDefaults(page, 'tx-audio');
  await expect(siteTx.getByRole('table', { name: 'Audio processing chain', exact: true })).toBeVisible();
  await expect(siteTx.getByRole('combobox', assignments)).toHaveCount(0);
  expect(calls).toHaveLength(3);
});

test('Interface applies hardware gains before Save and restores them on Discard', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true, interfaceTxAssignments: true, interfacePreview: true,
    interfaceGains: { input_gain_db: 3, output_a_gain_db: -2 } });
  await page.goto('/?view=configuration&port=' + portId);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const input = panel.getByRole('spinbutton', { name: 'Input gain (dB)', exact: true });
  await expect(panel.getByText(/gain changes take effect while you edit/)).toBeVisible();
  await panel.getByRole('combobox', { name: /Value type for.*Clip LED pin/ }).selectOption('integer');
  await panel.getByRole('spinbutton', { name: 'Clip LED pin', exact: true }).fill('3');
  await input.fill('-7');
  await expect(panel.getByText('Preview active', { exact: true })).toBeVisible();
  expect(calls).toHaveLength(1);
  expect(calls[0]).toMatchObject({ method: 'PUT', body: { base_etag: validator(1), configuration: {
    gpio: { clip_led_pin: null }, audio: { input_gain_db: -7, output_a_gain_db: -2 },
  } } });
  expect(calls[0].body.configuration.audio).not.toHaveProperty('output_b_gain_db');
  expect(calls[0].pathname.startsWith(interfacePreviewPath)).toBe(true);
  await panel.getByRole('button', { name: 'Discard draft', exact: true }).click();
  await expect(input).toHaveValue('3');
  await expect.poll(() => calls.map(call => call.method)).toEqual(['PUT', 'DELETE']);
  expect(calls[1]).toMatchObject({ pathname: calls[0].pathname, etag: '"interface-preview"' });
});

test('the clip LED can use a numbered or named pin and Reset preserves its binding', async ({ page }) => {
  const calls = await installAuthoring(page, { configuredPort: true });
  await page.goto('/?view=configuration&port=' + portId);
  await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const type = page.getByRole('combobox', { name: /Value type for.*Clip LED pin/ });
  const numeric = page.getByRole('spinbutton', { name: 'Clip LED pin', exact: true });
  const text = page.getByRole('textbox', { name: 'Clip LED pin', exact: true });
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
const effectiveAccount = accountPath.replace('/configuration/', '/effective/');
const statusPath = mount + '/status/ports/' + portId + '/';
const operationsPath = mount + '/operations/';
const bootId = '2452bb78-32d4-484a-937c-787a20c0671b';
const requestPath = operationsPath + bootId + '/';
const credentialSlot = '/configuration/credentials/password';
const fixtureDial = '0015550100';
const echoNode = '000521';
const echoPermanentNode = '000523';
const echoParameter = node => '3' + node;
const allStarNode = '55553';
const fixtureOutgoingCall = '4234893f-26ae-4f44-b908-7725df34e642';

async function installPortManagement(page, syntheticReplacement, {
  dtmf = false, dtmfDigits = true, staleCredential = false, phoneAccount = true, outboundPhone = false, rig = false, connectionStatus = false, legacyBulkActions = false,
  permanentGroups = false, localGroupMembers = ['55555', '55554'], localGroupEditable = true, rigModel, echoSecondary = false,
  allStarAccount = false, siteGroupFields,
} = {}) {
  let revision = 1;
  let ownerGeneration = 3;
  let configured = true;
  const credentials = [];
  const operations = [];
  const credentialReads = [];
  const groupWrites = [];
  const groupsPath = portPath + 'permanent-groups/';
  const groupEffectivePath = effectivePath(groupsPath);
  const localGroup = {
    id: '2b733568-8a34-4d4f-a5a4-f572b4431e82', key: 'local-crew',
    configuration: { group_name: 'Local crew', remote_node: localGroupMembers },
  };
  const siteGroup = {
    id: '7c0d2b28-0701-415e-a05c-b641b3216dbd', key: 'site-net',
    configuration: { group_name: 'Site net', remote_node: ['55557', '55556'] },
    ...siteGroupFields,
  };
  const overrideGroupId = '88a38db0-4179-4d70-9e39-c01134648084';
  let overrideGroup;
  const memberPath = (collection, id) => collection + id + '/';
  const localGroupPath = memberPath(groupsPath, localGroup.id);
  const siteGroupPath = memberPath(sitePath + 'permanent-groups/', siteGroup.id);
  const overrideGroupPath = memberPath(groupsPath, overrideGroupId);
  const groupsETag = () => '"fixture-group-list-' + revision + '"';
  const localGroupETag = () => '"fixture-local-group-' + revision + '"';
  const meta = () => ({ configuration_revision: 'fixture-' + revision });
  function authoredGroup(group, path) {
    return group && { ...group, meta: meta(),
      _links: { self: link(path), 'rpt:effective': link(effectivePath(path)) } };
  }
  function resolvedGroup(group, source) {
    return group && { id: group.id, key: group.key, effective: group.configuration, meta: meta(),
      _links: { self: link(memberPath(groupEffectivePath, group.id)), 'rpt:source': link(source) } };
  }
  const paths = {
    ...(permanentGroups && {
      '/configuration/ports/{port}/permanent-groups/': {
        get: {}, post: write('application/hal+json', 'permanent-group-create'),
      },
      '/configuration/ports/{port}/permanent-groups/{member}/': {
        get: {}, ...(localGroupEditable && { patch: write('application/json-patch+json') }),
      },
    }),
    '/configuration/ports/{port}/protocols/echolink/{member}/': {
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
  const scopedActions = ['pause_permanent_links', 'resume_permanent_links', 'disconnect_all'];
  const linkActions = $defs.linkCommandAction.oneOf.filter(({ properties }) =>
    ['connect', 'connect_permanent', 'disconnect', 'disconnect_permanent', ...scopedActions].includes(properties.action.const))
    .map(variant => {
      if (!scopedActions.includes(variant.properties.action.const)) return variant;
      const { link_type: _linkType, ...properties } = variant.properties;
      return { ...variant, properties: legacyBulkActions ? properties
        : { ...properties, link_type: { enum: ['allstarlink', 'echolink'] } } };
    });
  const phoneActions = $defs.phoneCommandAction.oneOf.filter(({ properties }) =>
    properties.action.const === 'phone_hangup' || (outboundPhone && properties.action.const === 'phone_dial'))
    .map(variant => variant.properties.action.const === 'phone_hangup' ? {
      ...variant, properties: { ...variant.properties, parameter: { type: 'string' } },
    } : variant);
  const phonePath = portPath + 'protocols/phone-patch/';
  const phoneMembers = phoneAccount ? ['2e706903-b83d-4569-8329-6894d95fa9c1'] : [];
  const allStarPath = portPath + 'protocols/allstarlink/';
  const allStarId = '662ec108-e2fd-4618-92b3-a5ac36065e8d';
  const allStarMember = allStarPath + allStarId + '/';
  const phoneCall = outboundPhone ? {
    call_id: fixtureOutgoingCall, account: phoneMembers[0], generation: 1,
    direction: 'outgoing', phase: 'attached', attached: true, muted: false, active: true,
  } : { call_id: accountId, active: true };
  const digitFields = dtmfDigits ? { digits: { type: 'string', minLength: 1, maxLength: 4096, pattern: '^[0-9A-D*#]+$' } } : {};
  const digits = { ...object({ action: { const: 'execute_dtmf' }, ...digitFields }),
    required: ['action', ...Object.keys(digitFields)] };
  const snapshotPath = mount + '/status/snapshot/';
  const streamPath = mount + '/status/stream/';
  const links = {
    [accountId]: { type: 'echolink', node: echoNode, state: 'connected', permanent: false, muted: false, active: true },
    'echo-permanent': {
      type: 'echolink', node: echoPermanentNode, state: 'connected', permanent: true,
      muted: false, active: false, connection_generation: '1',
    },
    'asl-other': { type: 'allstarlink', node: allStarNode, state: 'connected', permanent: true, muted: false, active: true },
    [bootId]: { type: 'webrtc', media_binding: bootId, state: 'connected', active: true },
  };
  let calls = phoneAccount && !outboundPhone ? { [phoneCall.call_id]: phoneCall } : {};
  let echoRegistration = { registered: true, state: 'registered' };
  const echoSecondaryId = '7634bc7d-5845-468c-a72e-3a7ed9110220';
  const echoSecondaryPath = echoPath + echoSecondaryId + '/';
  const statusStream = Promise.withResolvers();
  let sendEvent;
  if (connectionStatus) {
    let latest;
    await installFixture(page, { statusSnapshot: (selection, cut) => {
      const data = { ...cut, boot_id: bootId, active_revision: 'fixture-' + revision };
      if (selection.ports.includes(portId)) {
        data.status.ports[portId] = {
          identity: { id: portId }, links,
          link_registrations: { registrations: { [accountId]: echoRegistration,
            ...(echoSecondary && { [echoSecondaryId]: { registered: false, state: 'unavailable' } }),
          } },
          phone_patch: { calls, registrations: phoneAccount
            ? { [phoneMembers[0]]: { registered: true, state: 'registered' } } : {} },
        };
      }
      latest = data;
      return latest;
    } });
    await page.routeWebSocket('**' + streamPath + '**', socket => {
      let seq = 1;
      socket.send(JSON.stringify({ type: 'snapshot', seq: '1', boot_id: bootId, data: latest }));
      sendEvent = (subject, kind, operation, data) => {
        const next = String(++seq);
        socket.send(JSON.stringify({ type: 'event', seq: next, boot_id: bootId, state_cursor: next,
          monotonic_ms: String(10 + seq), scope: { port_id: portId }, subject, kind, operation, data }));
      };
      statusStream.resolve();
    });
  }
  const resources = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath),
      describedby: link('openapi.json'), 'rpt:operations': link(operationsPath),
      ...(rigModel && { 'rpt:rig-control-options': link(mount + '/rig-control/options/') }),
    } }),
    ...(rigModel && { [mount + '/rig-control/options/']: () => ({ backends: { hamlib: {
      model_capabilities: { RIG_MODEL_SA818U: rigModel },
    } } }) }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths }),
    [sitePath]: () => ({ configuration: { name: 'Fixture station' }, _links: {} }),
    [portsPath]: () => ({ _links: { item: [link(portPath)] } }),
    [portPath]: () => ({ configuration: { name: 'Fixture port' }, id: portId, _links: {
      'rpt:protocols': link(portPath + 'protocols/'), 'rpt:sections': [link(echoPath)], 'rpt:echolink': link(echoPath), 'rpt:status': link(statusPath),
      'rpt:phone-patch': link(phonePath),
      ...(permanentGroups && { 'rpt:permanent-groups': link(groupsPath) }),
      ...(rig && { 'rpt:control': link(portPath + 'control/'), 'rpt:limits': link(portPath + 'limits/') }),
    } }),
    ...(permanentGroups && {
      [groupsPath]: () => {
        const members = [localGroup.id, ...(overrideGroup ? [overrideGroupId] : [])];
        return { configuration: { members }, meta: meta(), _links: { self: link(groupsPath),
          'rpt:effective': link(groupEffectivePath), item: members.map(id => link(memberPath(groupsPath, id))) } };
      },
      [groupEffectivePath]: () => {
        const members = [localGroup.id, overrideGroup?.id ?? siteGroup.id];
        return { effective: { members }, meta: meta(), _links: { self: link(groupEffectivePath),
          item: members.map(id => link(memberPath(groupEffectivePath, id))) } };
      },
      [localGroupPath]: () => authoredGroup(localGroup, localGroupPath),
      [siteGroupPath]: () => authoredGroup(siteGroup, siteGroupPath),
      [overrideGroupPath]: () => authoredGroup(overrideGroup, overrideGroupPath),
      [memberPath(groupEffectivePath, localGroup.id)]: () => resolvedGroup(localGroup, localGroupPath),
      [memberPath(groupEffectivePath, siteGroup.id)]: () => overrideGroup ? undefined : resolvedGroup(siteGroup, siteGroupPath),
      [memberPath(groupEffectivePath, overrideGroupId)]: () => resolvedGroup(overrideGroup, overrideGroupPath),
      [effectivePath(siteGroupPath)]: () => ({ effective: siteGroup.configuration, meta: meta() }),
      [schemaPath('permanent-group-create')]: () => ({
        ...configuration(object($defs.permanentLink.properties)),
        properties: { key: { type: 'string' }, configuration: object($defs.permanentLink.properties) },
      }),
    }),
    [portPath + 'control/']: () => ({ _links: { 'rpt:effective': link(portPath + 'effective-control/') } }),
    [portPath + 'effective-control/']: () => ({ effective: { enabled: true, ...(rigModel && {
      backend: 'hamlib', hamlib: { model: 'RIG_MODEL_SA818U', device: '/dev/ttyUSB0' },
    }) } }),
    [portPath + 'limits/']: () => ({ _links: { 'rpt:effective': link(portPath + 'effective-limits/') } }),
    [portPath + 'effective-limits/']: () => ({ effective: { modes: ['AM', 'USB'] } }),
    [phonePath]: () => ({ configuration: { members: phoneMembers },
      _links: { item: phoneMembers.map(id => link(phonePath + id + '/')) } }),
    ...(phoneAccount && { [phonePath + phoneMembers[0] + '/']: () => ({
      id: phoneMembers[0], configuration: { provider: { username: '1234' } },
      _links: { self: link(phonePath + phoneMembers[0] + '/') },
    }) }),
    ...(allStarAccount && {
      [allStarPath]: () => ({ configuration: { members: [allStarId] }, _links: { item: [link(allStarMember)] } }),
      [allStarMember]: () => ({ id: allStarId, configuration: { node_number: 55552 },
        _links: { self: link(allStarMember) } }),
    }),
    [echoPath]: () => ({ configuration: { members: [accountId, ...(echoSecondary ? [echoSecondaryId] : [])] },
      _links: { item: [link(accountPath), ...(echoSecondary ? [link(echoSecondaryPath)] : [])] } }),
    ...(echoSecondary && { [echoSecondaryPath]: () => ({
      id: echoSecondaryId, configuration: { name: 'Regional EchoLink', callsign: 'N0CALL-R', node_number: 522 },
      _links: { self: link(echoSecondaryPath) },
    }) }),
    [portPath + 'protocols/']: () => ({ _links: {
      'rpt:echolink': link(echoPath), ...(phoneAccount && { 'rpt:phone-patch': link(phonePath) }),
      ...(allStarAccount && { 'rpt:allstarlink': link(allStarPath) }),
    } }),
    [accountPath]: () => {
      credentialReads.push(validator(revision));
      return { id: accountId, configuration: { callsign: 'N0CALL', node_number: 521 },
        meta: { credentials: { password_configured: configured }, secrets_state: 'ready' },
        _links: { self: link(accountPath), profile: link(profilePath('echolink')), 'rpt:effective': link(effectiveAccount) } };
    },
    [effectiveAccount]: () => ({ effective: { callsign: 'N0CALL', node_number: 521 } }),
    [profilePath('echolink')]: () => ({ profile: 'echolink', _links: { describedby: link(schemaPath('echolink')) } }),
    [schemaPath('echolink')]: () => configuration(object({ callsign: { type: 'string' }, node_number: { type: 'integer' },
      credentials: object({ password: { type: 'string', writeOnly: true } }),
    })),
    [statusPath]: () => ({ status: { active_revision: 'fixture-' + revision, owner_generation: ownerGeneration },
      _links: { ...(connectionStatus && {
        'rpt:status-snapshot': link(snapshotPath), 'rpt:status-stream': link(streamPath),
      }) } }),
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
      desired_revision: 'fixture-' + revision, storage: 'ready', historical_activation: 'confirmed' } }),
  };
  const admitted = action => (rig && action.action === 'radio') || (dtmf && action.action === 'execute_dtmf')
    || (allStarAccount && action.action === 'connect' && action.parameter === allStarNode)
    || [echoParameter(echoNode), echoParameter(echoPermanentNode)].includes(action.parameter)
    || (scopedActions.includes(action.action) && action.link_type === 'echolink')
    || (outboundPhone && phoneAccount && ((action.action === 'phone_dial' && action.parameter === fixtureDial)
      || (action.action === 'phone_hangup' && action.parameter === fixtureOutgoingCall)));
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const { pathname } = new URL(request.url());
    const method = request.method();
    if (method === 'GET') {
      const record = operations.find(entry => entry.path === pathname && admitted(entry.body.action));
      if (pathname === snapshotPath && connectionStatus) return route.fallback();
      const action = record?.body.action.action;
      if (outboundPhone && ['phone_dial', 'phone_hangup'].includes(action)) {
        const attached = action === 'phone_dial';
        if (attached !== Object.hasOwn(calls, phoneCall.call_id)) {
          calls = attached ? { [phoneCall.call_id]: phoneCall } : {};
          sendEvent?.({ type: 'call', id: phoneCall.call_id, generation: '1' },
            attached ? 'phone_patch.call_attached' : 'phone_patch.call_disconnected',
            attached ? 'upsert' : 'remove', attached ? phoneCall : {});
        }
      }
      const body = record ? {
        _links: { self: link(pathname) },
        receipt: { state: 'completed', outcomes: [
          ...(record.body.action.action === 'execute_dtmf' ? [{ target: bootId, outcome: 'admitted',
            result: { text: 'Other fixture port response' } }] : []),
          { target: portId, outcome: 'admitted',
          result: record.body.action.action === 'execute_dtmf' ? { text: 'Remote reporting enabled' } : { id: bootId },
        }] },
      } : resources[pathname]?.();
      const ETag = permanentGroups && pathname === groupsPath ? groupsETag()
        : permanentGroups && pathname === localGroupPath ? localGroupETag() : validator(revision);
      return route.fulfill({ status: body ? 200 : 404, headers: { ETag }, json: body ?? {} });
    }
    if (permanentGroups && ((method === 'PATCH' && pathname === localGroupPath) || (method === 'POST' && pathname === groupsPath))) {
      const etag = request.headers()['if-match'];
      const body = request.postDataJSON();
      groupWrites.push({ method, path: pathname, etag, body });
      const creating = method === 'POST';
      if (etag !== (creating ? groupsETag() : localGroupETag())) {
        return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      }
      const member = creating ? overrideGroupPath : localGroupPath;
      if (creating) overrideGroup = { id: overrideGroupId, ...body };
      else localGroup.configuration.remote_node = body[0].value;
      revision++;
      return route.fulfill({ status: creating ? 201 : 202, headers: creating ? { Location: member } : {},
        json: { desired_revision: 'fixture-' + revision, _links: {
          self: link(member), up: link(groupsPath), 'rpt:changes': link(changesPath),
        } } });
    }
    if (method === 'PATCH' && pathname === accountPath) {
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
  return { credentials, credentialReads, groupWrites, operations, updateOwner, statusReady: statusStream.promise,
    updateEchoPause(paused) {
      echoRegistration = { ...echoRegistration, permanent_links_paused: paused };
      sendEvent?.({ type: 'registration', id: accountId }, 'link.registration_changed', 'upsert', echoRegistration);
    },
    updateLink(id, state) {
      if (state) links[id] = state;
      else delete links[id];
      sendEvent?.({ type: 'link', id }, state ? 'link.updated' : 'link.disconnected',
        state ? 'upsert' : 'remove', state ?? {});
    } };
}

test('credential edits omit, mask, replace and clear while refreshing the validator', async ({ page }) => {
  const synthetic = globalThis.crypto.randomUUID();
  const { credentials, credentialReads } = await installPortManagement(page, synthetic);
  await page.goto('/?view=configuration&port=' + portId);
  const editor = await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  const discard = editor.getByRole('button', { name: /^Discard/ });
  const clear = editor.getByRole('button', { name: 'Clear saved password', exact: true });
  const password = editor.getByLabel('Password', { exact: true });

  await expect(password).toHaveAttribute('type', 'password');
  await expect(password).toHaveAttribute('autocomplete', 'new-password');
  await expect(password).not.toHaveValue('');
  const placeholder = await password.inputValue();
  await expect(save).toBeDisabled();
  await password.fill(synthetic);
  expect((await editor.textContent()).includes(synthetic)).toBe(false);
  await discard.click();
  await expect(password).toHaveValue(placeholder);
  await expect(save).toBeDisabled();
  await clear.click();
  await expect(password).toHaveValue('');
  await expect(save).toBeEnabled();
  await editor.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await expect(password).toHaveValue(placeholder);
  await discard.click();
  await expect(save).toBeDisabled();
  expect(credentials).toHaveLength(0);

  await password.fill(synthetic);
  await save.click();
  await expect(editor.getByText(/Desired revision.*fixture-2/)).toBeVisible();
  await expect.poll(() => credentialReads).toContain(validator(2));
  await expect(password).toHaveValue(placeholder);
  await clear.click();
  await expect(password).toHaveValue('');
  expect(credentials).toHaveLength(1);
  await save.click();
  await expect.poll(() => credentialReads).toContain(validator(3));
  await expect(password).toHaveValue('');
  await expect(clear).toHaveCount(0);
  await expect(save).toBeDisabled();
  expect(credentials).toEqual([
    { etag: '"fixture-1"', op: 'replace', path: credentialSlot, count: 1, replacement: true, cleared: false },
    { etag: '"fixture-2"', op: 'replace', path: credentialSlot, count: 1, replacement: false, cleared: true },
  ]);
});

test('an interrupted account roster read keeps the last known rows after a credential save', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { credentials } = await installPortManagement(page, replacement);
  let interrupted = 0;
  await page.route('**' + echoPath, route => {
    if (!credentials.length || route.request().method() !== 'GET') return route.fallback();
    interrupted++;
    return route.fulfill({ status: 503, json: { error: 'unavailable' } });
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  const editor = await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  const password = editor.getByLabel('Password', { exact: true });
  await password.fill(replacement);
  await editor.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => interrupted).toBe(3);
  await expect(password).toBeEnabled();
  await page.keyboard.press('Escape');
  await expect(editor).toHaveCount(0);

  const accounts = page.getByRole('main');
  await expect(accounts.getByRole('alert')).toContainText('The controller request failed.');
  await expect(accounts.getByRole('rowheader', { name: 'EchoLink', exact: true })).toBeVisible();
  await expect(accountMenu(accounts, 'EchoLink')).toBeFocused();
  expect(credentials).toEqual([{ etag: validator(1), op: 'replace', path: credentialSlot, count: 1,
    replacement: true, cleared: false }]);
});

test('a stale credential save requires a fresh deliberate password replacement', async ({ page }) => {
  const replacement = globalThis.crypto.randomUUID();
  const { credentials, credentialReads } = await installPortManagement(page, replacement, { staleCredential: true });
  await page.goto('/?view=configuration&port=' + portId);
  const editor = await openConfigurationTask(page, 'Link & Phone Accounts', 'EchoLink');
  const password = editor.getByLabel('Password', { exact: true });
  const save = editor.getByRole('button', { name: 'Save', exact: true });
  await expect(password).not.toHaveValue('');
  const placeholder = await password.inputValue();
  await password.fill(globalThis.crypto.randomUUID());
  await save.click();

  await expect(editor.getByRole('alert')).toContainText('The configuration changed after you opened this draft.');
  await expect(password).toHaveValue(placeholder);
  await expect(editor.getByText(/Desired revision.*was saved/)).toHaveCount(0);
  const compare = editor.getByRole('button', { name: 'Review draft against current values', exact: true });
  await expect(compare).toBeEnabled();
  await compare.press('Enter');
  await expect(editor.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(save).toBeDisabled();
  await expect(password).toHaveValue(placeholder);
  expect(credentialReads).toContain(validator(2));
  expect(credentials).toHaveLength(1);

  await password.fill(replacement);
  expect(credentials).toHaveLength(1);
  await save.click();
  await expect(editor.getByText(/Desired revision.*fixture-3/)).toBeVisible();
  expect(credentials).toEqual([
    { etag: validator(1), op: 'replace', path: credentialSlot, count: 1, replacement: false, cleared: false },
    { etag: validator(2), op: 'replace', path: credentialSlot, count: 1, replacement: true, cleared: false },
  ]);
});

async function hashCredentials(page, replacement, { stale = false, lockConfigured = true } = {}) {
  const target = sitePath + 'command/settings/credentials/';
  const profile = profilePath('command-credentials');
  const schema = schemaPath('command-credentials');
  const openapi = mount + '/openapi.json';
  const hash = { type: 'string', writeOnly: true };
  const calls = [];
  let revision = 1;
  await installFixture(page, { resources: {
    [mount + '/']: { _links: { 'rpt:site': link(sitePath), describedby: link(openapi) } },
    [sitePath]: { configuration: { name: 'Fixture station' }, _links: {
      'rpt:command': link(sitePath + 'command/settings/'),
    } },
    [sitePath + 'command/settings/']: { configuration: { muting: false }, _links: {
      'rpt:sections': [link('credentials/')], 'rpt:credentials': link('credentials/'),
    } },
    [profile]: { profile: 'command-credentials', _links: { describedby: link(schema) } },
    [schema]: configuration(object({ admin: object({ lock_hash: hash, unlock_hash: hash }) })),
    [openapi]: { servers: [{ url: mount }], paths: {
      '/configuration/site/command/settings/credentials/': { get: {}, patch: write('application/json-patch+json') },
    } },
  } });
  await page.route('**' + target, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const [change, ...extra] = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], op: change?.op, path: change?.path,
        replacementMatched: change?.value === replacement, extra: extra.length });
      revision++;
      if (stale && calls.length === 1) {
        return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
      }
      return route.fulfill({ status: 202, json: { desired_revision: 'fixture-' + revision } });
    }
    return route.fulfill({ headers: { ETag: validator(revision) }, json: {
      meta: { credentials: { lock_configured: lockConfigured, unlock_configured: true }, secrets_state: 'ready' },
      _links: { self: link(target), profile: link(profile) },
    } });
  });
  await page.goto('/?view=configuration');
  await openConfigurationTask(page, 'Station', 'DTMF Commands');
  await openNavigationPage(page, 'Station', 'DTMF Commands', 'Credentials');
  return calls;
}

test('DTMF lock credential rejects a truncated PHC output before saving', async ({ page }) => {
  // Public shape-only bytes, independent of any DTMF code.
  const prefix = '$argon2id$v=19$m=8192,t=2,p=1$' + btoa('example-test-salt').replace(/=+$/, '') + '$';
  const replacement = prefix + btoa('x'.repeat(32)).replace(/=+$/, '');
  const calls = await hashCredentials(page, replacement);
  const name = 'DTMF lock credential hash';
  await page.getByRole('combobox', { name: /Change.*DTMF lock credential hash/ }).selectOption('replace');
  const input = page.getByLabel(name, { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(input).toHaveAttribute('type', 'password');
  await input.fill(prefix + 'A');
  await save.click();
  const feedback = page.getByRole('alert');
  await feedback.getByRole('button', { name, exact: true }).press('Enter');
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

test('a stale DTMF lock credential requires entering the hash again after review', async ({ page }) => {
  const prefix = '$argon2id$v=19$m=8192,t=2,p=1$' + btoa('example-test-salt').replace(/=+$/, '') + '$';
  const replacement = prefix + btoa('x'.repeat(32)).replace(/=+$/, '');
  const calls = await hashCredentials(page, replacement, { stale: true });
  const field = page.getByRole('combobox', { name: /Change.*DTMF lock credential hash/ });
  const input = page.getByLabel('DTMF lock credential hash', { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const review = page.getByRole('button', { name: 'Review draft against current values', exact: true });

  await field.selectOption('replace');
  await input.fill(replacement);
  await save.press('Enter');
  await expect(input).toHaveCount(0);
  await review.press('Enter');
  await expect(field).toHaveValue('omit');
  await expect(input).toHaveCount(0);
  expect(calls).toHaveLength(1);

  await field.selectOption('replace');
  await expect(input).toHaveValue('');
  await input.fill(replacement);
  await save.press('Enter');
  const change = { op: 'replace', path: '/configuration/admin/lock_hash', replacementMatched: true, extra: 0 };
  await expect.poll(() => calls).toEqual([
    { ...change, etag: validator(1) }, { ...change, etag: validator(2) },
  ]);
  await expect(input).toHaveCount(0);
});

test('keeping an unconfigured DTMF lock credential discards an invalid draft without saving', async ({ page }) => {
  const calls = await hashCredentials(page, undefined, { lockConfigured: false });
  const lock = page.getByRole('group', { name: 'DTMF lock credential hash', exact: true });
  const field = lock.getByRole('combobox');
  const input = lock.getByLabel('DTMF lock credential hash', { exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(lock.getByText('Credential unconfigured', { exact: true })).toBeVisible();
  await field.selectOption('replace');
  await input.fill('incomplete-hash');
  await save.press('Enter');
  await expect(page.getByRole('alert').getByRole('button', { name: 'DTMF lock credential hash', exact: true })).toBeVisible();

  await field.selectOption('omit');
  await expect(input).toHaveCount(0);
  await expect(page.getByRole('alert')).toHaveCount(0);
  await save.press('Enter');
  await expect(save).toBeEnabled();
  await expect(lock.getByText('Credential unconfigured', { exact: true })).toBeVisible();
  expect(calls).toEqual([]);
});

const menuItem = (page, name) => page.getByRole('menuitem', { name, exact: true });

test('Accounts connection menus and tables remain accessible at 320 CSS pixels', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 780 });
  await installPortManagement(page, undefined, { connectionStatus: true });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  const table = page.getByRole('table', { name: 'Accounts', exact: true });
  await expect(table).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  await chooseAccountAction(page, 'EchoLink', 'Connections');
  const dialog = page.getByRole('dialog', { name: /EchoLink.*Connections/ });
  await expect(dialog.getByRole('table').getByRole('row')).toHaveCount(3);
  await dialog.getByRole('button', { name: homeActionName(echoNode, 'Actions for') }).press('ArrowDown');
  await expect(menuItem(page, 'Disconnect')).toBeFocused();
  const report = await new AxeBuilder({ page }).include('dialog[open]')
    .options({ rules: { 'color-contrast-enhanced': { enabled: true } } }).analyze();
  expect(report.violations).toEqual([]);
  expect(report.passes.some(({ id }) => id === 'color-contrast-enhanced')).toBe(true);
});

test('Accounts lists registration and connected link counts and offers account-scoped actions', async ({ page }) => {
  await installPortManagement(page, undefined, { connectionStatus: true, phoneAccount: false });
  await page.goto('/?port=' + portId);
  const panel = await openNavigationPage(page, 'Links and Phone Patch', 'Accounts');
  const table = panel.getByRole('table');
  await expect(table.getByRole('columnheader', { name: 'Registered', exact: true })).toBeVisible();
  await expect(table.getByRole('columnheader', { name: 'Link Status', exact: true })).toBeVisible();
  const echoRow = table.getByRole('row').filter({
    has: page.getByRole('rowheader', { name: 'EchoLink', exact: true }),
  });
  await expect(echoRow).not.toContainText(accountId);
  await expect(echoRow.getByRole('cell', { name: /^(Yes|Registered)$/i })).toBeVisible();
  await expect(echoRow.getByRole('cell', { name: /1\u2069? temporary.*1\u2069? permanent/i })).toBeVisible();

  const trigger = accountMenu(echoRow, 'EchoLink');
  await trigger.press('Enter');
  for (const name of ['Connections', 'Edit', 'Pause Permanent Links', 'Disconnect All',
    'Connect Link', 'Connect Permanent Link']) {
    await expect(menuItem(page, name)).toBeVisible();
  }
  await expect(menuItem(page, 'Disconnect All')).toBeEnabled();
  await menuItem(page, 'Connections').press('Enter');
  const connections = page.getByRole('dialog', { name: /Connections/ });
  const peers = connections.getByRole('table');
  await expect(peers.getByRole('row')).toHaveCount(3);
  for (const node of [echoNode, echoPermanentNode]) {
    const row = peers.getByRole('row').filter({ hasText: node });
    const actions = row.getByRole('cell').last().getByRole('button', { name: homeActionName(node, 'Actions for') });
    await actions.press('Enter');
    await expect(menuItem(page, 'Disconnect')).toBeEnabled();
    await page.keyboard.press('Escape');
    await expect(actions).toBeFocused();
  }
  await expect(connections).not.toContainText('55553');
  await expect(connections).not.toContainText(bootId);
  await page.keyboard.press('Escape');
  await expect(connections).toHaveCount(0);
  await expect(trigger).toBeFocused();
});

test('multiple EchoLink accounts use distinct names and their own registration state', async ({ page }) => {
  await installPortManagement(page, undefined, { connectionStatus: true, phoneAccount: false, echoSecondary: true });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  const table = page.getByRole('table', { name: 'Accounts', exact: true });
  const row = name => table.getByRole('row').filter({ has: page.getByRole('rowheader', { name, exact: true }) });
  await expect(row('N0CALL').getByRole('cell', { name: 'Yes', exact: true })).toBeVisible();
  await expect(row('Regional EchoLink').getByRole('cell', { name: 'No', exact: true })).toBeVisible();
  await expect(row('Regional EchoLink').getByRole('cell', { name: '522', exact: true })).toBeVisible();
  await expect(table.getByRole('rowheader', { name: 'EchoLink', exact: true })).toHaveCount(0);
  await expect(table).not.toContainText(/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/i);
});

test('link dialogs preserve the node number, operating mode and exact network destination', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true,
  });
  await page.goto('/?view=connections&port=' + portId);
  await expect(page.getByRole('heading', { name: /Accounts$/, level: 1 })).toBeVisible();
  await expect(page).toHaveURL(/view=configuration&task=accounts/);

  for (const [title, command, node, mode] of [
    ['Connect Link', 'connect', echoNode, 'Monitor'],
    ['Connect Permanent Link', 'connect_permanent', echoPermanentNode, 'Receive and transmit'],
  ]) {
    await chooseAccountAction(page, 'EchoLink', title);
    const dialog = page.getByRole('dialog', { name: new RegExp(title, 'i') });
    const groupField = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
    if (command === 'connect_permanent') {
      await expect(groupField.locator('option:checked')).toHaveText('No group');
      await expect(groupField.getByRole('option', { name: 'Local crew' })).toHaveCount(1);
      await expect(groupField.getByRole('option', { name: 'Site net' })).toHaveCount(1);
    } else {
      await expect(groupField).toHaveCount(0);
    }
    const parameter = dialog.getByLabel(/node number/i);
    const modeField = dialog.getByRole('combobox', { name: 'Operating mode', exact: true });
    const submit = dialog.getByRole('button', { name: title, exact: true });
    await expect(modeField.locator('option:checked')).toHaveText('Receive and transmit');
    await modeField.selectOption({ label: mode });
    if (command === 'connect') {
      for (const invalid of ['0', '4294967296']) {
        await parameter.fill(invalid);
        await submit.press('Enter');
        await expect(dialog.getByRole('alert')).toHaveText('Enter a valid node number for this account.');
        await expect(parameter).toHaveAttribute('aria-invalid', 'true');
        expect(operations).toHaveLength(0);
      }
    }
    await parameter.fill(node);
    await submit.press('Enter');
    await expect(dialog.getByText(/Completed/i)).toBeVisible();
    expect(operations.at(-1)).toMatchObject({
      create: '*', path: expect.stringMatching(new RegExp('^' + requestPath + '[0-9a-f-]{36}/$')),
      body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
        action: { action: command, mode: mode === 'Monitor' ? 'monitor' : 'transceive', parameter: echoParameter(node) } },
    });
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);
  }
  expect(operations).toHaveLength(2);
  expect(groupWrites).toHaveLength(0);
});

test('Connect Link keeps one operation in flight while the current owner is read', async ({ page }) => {
  const { operations, statusReady } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  await chooseAccountAction(page, 'EchoLink', 'Connect Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Link', exact: true });
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill(echoNode);
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let ownerReads = 0;
  await page.route('**' + statusPath, async route => {
    ownerReads++;
    started.resolve();
    await release.promise;
    return route.fallback();
  });

  const submit = dialog.getByRole('button', { name: 'Connect Link', exact: true });
  try {
    await submit.press('Enter');
    await started.promise;
    await expect(submit).toBeDisabled();
    await submit.evaluate(button => button.form.requestSubmit());
    expect(operations).toHaveLength(0);
  } finally {
    release.resolve();
  }
  await expect(dialog.getByText(/Completed/i)).toBeVisible();
  expect(ownerReads).toBe(1);
  expect(operations.map(({ body }) => body.action)).toEqual([
    { action: 'connect', parameter: echoParameter(echoNode), mode: 'transceive' },
  ]);
});

test('permanent link dialog omits Link Group without the port relation', async ({ page }) => {
  await installPortManagement(page, undefined, { connectionStatus: true, phoneAccount: false });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: /Connect Permanent Link/i });
  await expect(dialog.getByRole('combobox', { name: 'Operating mode', exact: true })).toBeVisible();
  await expect(dialog.getByRole('combobox', { name: 'Link Group', exact: true })).toHaveCount(0);
});

test('an EchoLink group rejects out-of-range nodes and retains only one copy of an existing member', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true, localGroupMembers: ['3005712'],
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: /Connect Permanent Link/i });
  await dialog.getByRole('combobox', { name: 'Link Group', exact: true }).selectOption({ label: 'Local crew' });
  const number = dialog.getByRole('textbox', { name: /Node number/i });
  const submit = dialog.getByRole('button', { name: /^(Connect|Connect Permanent Link)$/i });
  await expect(submit).toBeEnabled();
  for (const invalid of ['0', '4294967296']) {
    await number.fill(invalid);
    await submit.press('Enter');
    await expect(number).toHaveAttribute('aria-invalid', 'true');
    expect(groupWrites).toHaveLength(0);
    expect(operations).toHaveLength(0);
  }

  await number.fill('05712');
  await submit.press('Enter');
  await expect(dialog.getByText('This node is already in the selected group.', { exact: true })).toBeVisible();
  expect(groupWrites).toHaveLength(0);
  expect(operations).toHaveLength(0);

  await number.fill('5713');
  await submit.press('Enter');
  await expect(dialog.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(groupWrites.map(({ body }) => body)).toEqual([
    [{ op: 'add', path: '/configuration/remote_node', value: ['3005712', '3005713'] }],
  ]);
  expect(operations).toHaveLength(0);
});

for (const group of [
  {
    name: 'Local crew', source: 'authored port', existing: ['55555', '55554'],
    method: 'PATCH', etag: '"fixture-local-group-1"',
    path: portPath + 'permanent-groups/2b733568-8a34-4d4f-a5a4-f572b4431e82/',
  },
  {
    name: 'Site net', source: 'inherited site', existing: ['55557', '55556'],
    method: 'POST', etag: '"fixture-group-list-1"', path: portPath + 'permanent-groups/',
  },
]) {
  test('saves a permanent link into the ' + group.source + ' group and confirms activation', async ({ page }) => {
    const { groupWrites, operations } = await installPortManagement(page, undefined, {
      connectionStatus: true, phoneAccount: false, permanentGroups: true,
    });
    await page.goto('/?view=configuration&task=accounts&port=' + portId);
    await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
    const dialog = page.getByRole('dialog', { name: /Connect Permanent Link/i });
    const groupField = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
    await expect(groupField.locator('option:checked')).toHaveText('No group');
    await groupField.selectOption({ label: group.name });
    const mode = dialog.getByRole('combobox', { name: 'Operating mode', exact: true });
    await expect(mode.and(dialog.locator(':enabled'))).toHaveCount(0);
    await dialog.getByLabel(/node number/i).fill('5712');
    await dialog.getByRole('button', { name: /^(Connect|Connect Permanent Link)$/i }).press('Enter');
    await expect(dialog.getByText(/Active revision.*fixture-2/)).toBeVisible();

    const members = [...group.existing, '3005712'];
    const body = group.method === 'PATCH'
      ? [{ op: 'add', path: '/configuration/remote_node', value: members }]
      : { key: 'site-net', configuration: { group_name: group.name, remote_node: members } };
    expect(groupWrites).toEqual([{ method: group.method, path: group.path, etag: group.etag, body }]);
    expect(operations).toHaveLength(0);
  });
}

test('EchoLink peer mute follows controller status and stays scoped to that peer', async ({ page }) => {
  const { operations, statusReady, updateLink } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  await chooseAccountAction(page, 'EchoLink', 'Connections');
  const dialog = page.getByRole('dialog', { name: /EchoLink.*Connections/ });
  const row = dialog.getByRole('row').filter({ has: page.getByRole('rowheader', { name: echoNode, exact: true }) });
  const menu = row.getByRole('button', { name: homeActionName(echoNode, 'Actions for') });

  await menu.press('Enter');
  await menuItem(page, 'Mute').press('Enter');
  await expect.poll(() => operations.length).toBe(1);
  await expect(dialog.getByText(/Completed/i)).toBeVisible();
  await expect(row.getByRole('cell', { name: 'Muted', exact: true })).toHaveCount(0);
  updateLink(accountId, { type: 'echolink', node: echoNode, state: 'connected', permanent: false, muted: true, active: false });
  await expect(row.getByRole('cell', { name: 'Muted', exact: true })).toBeVisible();

  await menu.press('Enter');
  await menuItem(page, 'Unmute').press('Enter');
  await expect.poll(() => operations.length).toBe(2);

  const unnamedId = '4e79627d-8ca5-4be1-a582-601ef842a658';
  updateLink(unnamedId, { type: 'echolink', state: 'connected', permanent: false, active: false });
  const unnamed = dialog.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Unnamed link', exact: true }) });
  await expect(unnamed).toBeVisible();
  await expect(unnamed).not.toContainText(unnamedId);
  await unnamed.getByRole('button', { name: homeActionName('Unnamed link', 'Actions for') }).press('Enter');
  await expect(menuItem(page, 'Mute')).toBeDisabled();
  await expect(menuItem(page, 'Disconnect')).toBeDisabled();

  expect(operations.map(({ create, body }) => ({ create, body }))).toEqual(Array.from({ length: 2 }, () => ({
    create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'rx_mute_toggle', target: 'peer', parameter: echoParameter(echoNode) } },
  })));
});

test('a rejected permanent group save retains the number and can save to a permitted group', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true,
  });
  const groups = portPath + 'permanent-groups/';
  const local = groups + '2b733568-8a34-4d4f-a5a4-f572b4431e82/';
  const deniedWrites = [];
  await page.route('**' + local, route => {
    const request = route.request();
    if (request.method() !== 'PATCH') return route.fallback();
    deniedWrites.push(request.postDataJSON());
    return route.fulfill({ status: 403, contentType: 'application/hal+json', json: { error: 'forbidden' } });
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: /Connect Permanent Link/i });
  const group = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
  const number = dialog.getByRole('textbox', { name: 'Node number', exact: true });
  const submit = dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true });
  await group.selectOption({ label: 'Local crew' });
  await number.fill('5712');
  await submit.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The controller denied this request.');
  expect(deniedWrites).toEqual([[{ op: 'add', path: '/configuration/remote_node', value: ['55555', '55554', '3005712'] }]]);
  expect(groupWrites).toHaveLength(0);
  await expect(number).toHaveValue('5712');
  await expect(group).toHaveValue('local-crew');
  await expect(submit).toBeEnabled();

  await group.selectOption({ label: 'Site net' });
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  await submit.press('Enter');
  await expect(dialog.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(groupWrites).toEqual([{ method: 'POST', path: groups, etag: '"fixture-group-list-1"', body: {
    key: 'site-net', configuration: { group_name: 'Site net', remote_node: ['55557', '55556', '3005712'] },
  } }]);
  expect(operations).toHaveLength(0);
});

test('permanent link group choices require current settings and the matching write method', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true, localGroupEditable: false,
  });
  const groups = effectivePath(portPath + 'permanent-groups/');
  const member = groups + '7c0d2b28-0701-415e-a05c-b641b3216dbd/';
  let current = false;
  await page.route('**' + member, route => current ? route.fallback() : route.fulfill({
    json: { key: 'site-net', effective: { group_name: 'Site net', remote_node: ['55557'] },
      meta: { configuration_revision: 'older-revision' } },
  }));
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Permanent Link', exact: true });
  const group = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
  await expect(dialog.getByRole('alert')).toContainText('The controller is busy or the active configuration changed.');
  await expect(group).toHaveCount(0);
  expect(groupWrites).toHaveLength(0);
  expect(operations).toHaveLength(0);
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);

  current = true;
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  await expect(group.getByRole('option', { name: 'Site net', exact: true })).toHaveCount(1);
  await expect(group.getByRole('option', { name: 'Local crew', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  await group.selectOption({ label: 'Site net' });
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('5712');
  await dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true }).press('Enter');
  await expect(dialog.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(groupWrites.map(({ body }) => body)).toEqual([
    { key: 'site-net', configuration: { group_name: 'Site net', remote_node: ['55557', '55556', '3005712'] } },
  ]);
  expect(operations).toHaveLength(0);
});

test('an inherited permanent group with an opaque key uses an unnamed label', async ({ page }) => {
  const key = '8add69d2-b901-4520-910b-166cd27a5ef1';
  const groups = portPath + 'permanent-groups/';
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true,
    siteGroupFields: { key, configuration: { remote_node: ['55557', '55556'] } },
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Permanent Link', exact: true });
  const group = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
  const unnamed = group.getByRole('option', { name: /Unnamed member.*2/ });
  await expect(unnamed).toBeAttached();
  await expect(group).not.toContainText(key);
  await group.selectOption({ label: await unnamed.textContent() });
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('5712');
  await dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true }).press('Enter');
  await expect(dialog.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(groupWrites).toEqual([{ method: 'POST', path: groups, etag: '"fixture-group-list-1"', body: {
    key, configuration: { remote_node: ['55557', '55556', '3005712'] },
  } }]);
  expect(operations).toHaveLength(0);
});

test('a permanent link can connect directly when its group projection is unavailable', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true,
  });
  const groups = portPath + 'permanent-groups/';
  await page.route('**' + groups, route => route.fulfill({ json: { _links: { self: link(groups), item: [] } } }));
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  const roster = page.waitForResponse(response => new URL(response.url()).pathname === groups);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Permanent Link', exact: true });
  await roster;
  await expect(dialog.getByRole('combobox', { name: 'Link Group', exact: true })).toHaveCount(0);
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('521');
  await dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true }).press('Enter');
  await expect(dialog.getByText(/Completed/i)).toBeVisible();
  expect(operations.map(({ body }) => body.action)).toEqual([
    { action: 'connect_permanent', parameter: echoParameter(echoNode), mode: 'transceive' },
  ]);
  expect(groupWrites).toHaveLength(0);
});

test('a permanent link can use an available group while an inherited group is incomplete', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true,
  });
  const groups = portPath + 'permanent-groups/';
  const inherited = effectivePath(groups) + '7c0d2b28-0701-415e-a05c-b641b3216dbd/';
  const local = groups + '2b733568-8a34-4d4f-a5a4-f572b4431e82/';
  await page.route('**' + inherited, route => route.fulfill({
    json: { key: 'site-net', meta: { configuration_revision: 'fixture-1' } },
  }));

  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Permanent Link', exact: true });
  const group = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
  await expect(group.getByRole('option')).toHaveText(['No group', 'Local crew']);
  await group.selectOption({ label: 'Local crew' });
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('5712');
  await dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true }).press('Enter');
  await expect(dialog.getByText(/Active revision.*fixture-2/)).toBeVisible();
  expect(groupWrites).toEqual([{ method: 'PATCH', path: local, etag: '"fixture-local-group-1"',
    body: [{ op: 'add', path: '/configuration/remote_node', value: ['55555', '55554', '3005712'] }] }]);
  expect(operations).toHaveLength(0);
});

test('closing a permanent group dialog aborts its pending write without starting a direct link', async ({ page }) => {
  const { groupWrites, operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, permanentGroups: true,
  });
  const local = portPath + 'permanent-groups/2b733568-8a34-4d4f-a5a4-f572b4431e82/';
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  let attempts = 0;
  await page.route('**' + local, async route => {
    if (route.request().method() !== 'PATCH') return route.fallback();
    attempts++;
    started.resolve(route.request());
    await release.promise;
    return route.abort();
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connect Permanent Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Permanent Link', exact: true });
  const group = dialog.getByRole('combobox', { name: 'Link Group', exact: true });
  const submit = dialog.getByRole('button', { name: 'Connect Permanent Link', exact: true });
  await group.selectOption({ label: 'Local crew' });
  await dialog.getByRole('textbox', { name: 'Node number', exact: true }).fill('5712');
  try {
    await submit.press('Enter');
    const request = await started.promise;
    const canceled = page.waitForEvent('requestfailed', event => event === request);
    await expect(submit).toBeDisabled();
    await submit.evaluate(button => button.form.requestSubmit());
    await page.keyboard.press('Escape');
    await expect(dialog).toHaveCount(0);
    await canceled;
  } finally {
    release.resolve();
  }
  await expect(accountMenu(page.getByRole('main'), 'EchoLink')).toBeFocused();
  expect(attempts).toBe(1);
  expect(groupWrites).toHaveLength(0);
  expect(operations).toHaveLength(0);
});

test('Connections remains readable while an account action checks the active owner', async ({ page }) => {
  const { operations, statusReady, updateOwner } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + statusPath, async route => {
    started.resolve();
    await release.promise;
    return route.fallback();
  }, { times: 1 });

  const connections = page.getByRole('dialog', { name: /EchoLink.*Connections/ });
  try {
    await chooseAccountAction(page, 'EchoLink', 'Pause Permanent Links');
    await started.promise;
    await chooseAccountAction(page, 'EchoLink', 'Connections');
    const row = connections.getByRole('row').filter({
      has: page.getByRole('rowheader', { name: echoPermanentNode, exact: true }),
    });
    await expect(row).toBeVisible();
    await row.getByRole('button', { name: homeActionName(echoPermanentNode, 'Actions for') }).press('Enter');
    await expect(menuItem(page, 'Disconnect')).toBeDisabled();
    await expect(menuItem(page, 'Mute')).toBeDisabled();
    updateOwner({ revision: 2, generation: 4 });
  } finally {
    release.resolve();
  }
  await expect(connections.getByRole('alert')).toContainText('the active configuration changed');
  expect(operations).toHaveLength(0);
});

test('link row actions refuse to disconnect after an owner change until reviewed again', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page, undefined, { phoneAccount: false, connectionStatus: true });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await chooseAccountAction(page, 'EchoLink', 'Connections');
  const connections = page.getByRole('dialog', { name: /Connections/i });
  const row = connections.getByRole('row').filter({ hasText: echoPermanentNode });
  const rowMenu = row.getByRole('button', { name: homeActionName(echoPermanentNode, 'Actions for') });
  const openDisconnect = async () => {
    await rowMenu.press('Enter');
    await menuItem(page, 'Disconnect').press('Enter');
    const dialog = page.getByRole('dialog', { name: /Disconnect/i });
    await expect(dialog.getByRole('button', { name: 'Disconnect', exact: true })).toBeEnabled();
    return dialog;
  };

  let dialog = await openDisconnect();
  updateOwner({ revision: 1, generation: 4 });
  await dialog.getByRole('button', { name: 'Disconnect', exact: true }).press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('the active configuration changed');
  expect(operations).toHaveLength(0);
  await page.keyboard.press('Escape');
  dialog = await openDisconnect();
  await dialog.getByRole('button', { name: 'Disconnect', exact: true }).press('Enter');
  await expect(dialog.getByText(/Completed/i)).toBeVisible();
  expect(operations).toEqual([{
    path: expect.stringMatching(new RegExp('^' + requestPath + '[0-9a-f-]{36}/$')),
    create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'disconnect_permanent', parameter: echoParameter(echoPermanentNode) } },
  }]);
});

test('a replaced connection cannot inherit a pending disconnect and a removed row restores modal focus', async ({ page }) => {
  const { operations, statusReady, updateLink } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  await chooseAccountAction(page, 'EchoLink', 'Connections');
  const heading = page.getByRole('heading', { name: /EchoLink.*Connections/ });
  await page.getByRole('button', { name: homeActionName(echoPermanentNode, 'Actions for') }).press('Enter');
  await menuItem(page, 'Disconnect').press('Enter');
  const confirm = page.getByRole('dialog', { name: 'Disconnect', exact: true });
  const submit = confirm.getByRole('button', { name: 'Disconnect', exact: true });
  await expect(submit).toBeEnabled();
  updateLink('echo-permanent', {
    type: 'echolink', node: echoPermanentNode, state: 'connected', permanent: true, connection_generation: '2',
  });
  await expect(submit).toBeDisabled();
  await expect(confirm.getByRole('alert')).toHaveText('This connection changed. Select it again.');
  expect(operations).toHaveLength(0);
  updateLink('echo-permanent');
  await expect(page.locator('dialog tr').filter({ hasText: echoPermanentNode })).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(heading).toBeFocused();
});

test('AllStarLink shows a peer with a reserved EchoLink number without enabling link actions', async ({ page }) => {
  const { operations, statusReady, updateLink } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, allStarAccount: true,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  updateLink('legacy-allstar-peer', { type: 'allstarlink', name: 'Legacy peer', node: echoParameter(echoNode),
    state: 'connected', permanent: false });
  await chooseAccountAction(page, 'AllStarLink', 'Connections');
  const dialog = page.getByRole('dialog', { name: /Connections/i });
  const row = dialog.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Legacy peer', exact: true }) });
  await row.getByRole('button', { name: homeActionName('Legacy peer', 'Actions for') }).press('Enter');
  await expect(menuItem(page, 'Disconnect')).toBeDisabled();
  await expect(menuItem(page, 'Mute')).toBeDisabled();
  await menuItem(page, 'Disconnect').press('Enter');
  await menuItem(page, 'Mute').press('Enter');
  expect(operations).toHaveLength(0);
});

test('account-wide link actions target the account protocol and update from the status stream', async ({ page }) => {
  const { operations, statusReady, updateEchoPause, updateLink } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  const trigger = accountMenu(page.getByRole('main'), 'EchoLink');
  const counts = page.getByRole('main').getByRole('row').filter({
    has: page.getByRole('rowheader', { name: 'EchoLink', exact: true }),
  }).getByRole('cell', { name: /temporary.*permanent/i });
  await expect(counts).toHaveText(/1\u2069? temporary.*1\u2069? permanent/i);
  await statusReady;

  const ownerResponse = Promise.withResolvers();
  await page.route('**' + statusPath, async route => {
    await ownerResponse.promise;
    await route.fallback();
  });
  await trigger.press('Enter');
  await menuItem(page, 'Disconnect All').press('Enter');
  const confirm = page.getByRole('dialog', { name: /Disconnect All/i });
  const submit = confirm.getByRole('button', { name: 'Disconnect All', exact: true });
  try {
    await expect(submit).toBeDisabled();
    await submit.evaluate(button => button.form.requestSubmit());
    expect(operations).toHaveLength(0);
  } finally {
    ownerResponse.resolve();
  }
  await expect(submit).toBeEnabled();
  await submit.press('Enter');
  await expect.poll(() => operations.length).toBe(1);
  await expect(confirm.getByText(/Completed/i)).toBeVisible();
  await page.keyboard.press('Escape');

  await chooseAccountAction(page, 'EchoLink', 'Pause Permanent Links');
  await expect.poll(() => operations.length).toBe(2);
  updateLink('echo-permanent');
  updateLink(accountId);
  updateEchoPause(true);
  await expect(counts).toHaveText(/0\u2069? temporary.*0\u2069? permanent/i);
  await trigger.press('Enter');
  await expect(menuItem(page, 'Disconnect All')).toBeDisabled();
  await expect(menuItem(page, 'Pause Permanent Links')).toHaveCount(0);
  const resume = menuItem(page, 'Resume Permanent Links');
  await expect(resume).toBeEnabled();
  await resume.press('Enter');
  await expect.poll(() => operations.length).toBe(3);

  expect(operations.map(({ create, body }) => ({ create, body }))).toEqual(
    ['disconnect_all', 'pause_permanent_links', 'resume_permanent_links'].map(action => ({
      create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
        action: { action, link_type: 'echolink' } },
    })));
});

test('leaving Accounts stops an unfinished action request and supports a fresh retry', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  const sent = Promise.withResolvers();
  const release = Promise.withResolvers();
  let attempts = 0;
  await page.route('**' + requestPath + '**', async route => {
    if (route.request().method() !== 'PUT' || ++attempts !== 1) return route.fallback();
    sent.resolve(route.request());
    await release.promise;
    return route.fulfill({ json: { receipt: { state: 'submitted' } } });
  });
  const pause = async () => {
    await accountMenu(page.getByRole('main'), 'EchoLink').press('Enter');
    const action = menuItem(page, 'Pause Permanent Links');
    await expect(action).toBeEnabled();
    await action.press('Enter');
  };
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  try {
    await pause();
    const request = await sent.promise;
    const canceled = page.waitForEvent('requestfailed', {
      predicate: failed => failed.method() === 'PUT' && failed.url() === request.url(),
    });
    await openConfigurationTask(page, 'General Settings', 'Port settings');
    await canceled;
    expect(operations).toHaveLength(0);
  } finally {
    release.resolve();
  }
  const accounts = await openNavigationPage(page, 'Links and Phone Patch', 'Accounts');
  await expect(accounts.getByText(/Completed/i)).toHaveCount(0);
  await pause();
  await expect(accounts.getByText(/Completed/i)).toBeVisible();
  expect(attempts).toBe(2);
  expect(operations.map(({ body }) => body.action)).toEqual([
    { action: 'pause_permanent_links', link_type: 'echolink' },
  ]);
});

test('account bulk controls stay disabled when HAL only advertises port-wide operations', async ({ page }) => {
  const { operations, statusReady } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, legacyBulkActions: true,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  await accountMenu(page.getByRole('main'), 'EchoLink').press('Enter');
  const disconnect = menuItem(page, 'Disconnect All');
  const pause = menuItem(page, 'Pause Permanent Links');
  await expect(menuItem(page, 'Connect Link')).toBeEnabled();
  await expect(disconnect).toBeDisabled();
  await expect(pause).toBeDisabled();
  await disconnect.press('Enter');
  await pause.press('Enter');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(operations).toHaveLength(0);
});

test('Disconnect All waits for a valid owner and announces a rejected operation', async ({ page }) => {
  const { operations, statusReady } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  let ownerMissing = true;
  await page.route('**' + statusPath, route => ownerMissing
    ? route.fulfill({ json: { status: { active_revision: 'fixture-1' } } })
    : route.fallback());
  const rejects = [];
  await page.route('**' + requestPath + '**', route => {
    if (route.request().method() !== 'PUT') return route.fallback();
    rejects.push(route.request().postDataJSON().configuration);
    return route.fulfill({ json: { receipt: { state: 'rejected', outcomes: [] } } });
  });
  const confirm = page.getByRole('dialog', { name: /Disconnect All/i });
  const submit = confirm.getByRole('button', { name: 'Disconnect All', exact: true });
  await chooseAccountAction(page, 'EchoLink', 'Disconnect All');
  await expect(confirm.getByRole('alert')).toBeVisible();
  await expect(submit).toBeDisabled();
  await submit.press('Enter');
  expect(rejects).toHaveLength(0);
  expect(operations).toHaveLength(0);

  await page.keyboard.press('Escape');
  ownerMissing = false;
  await chooseAccountAction(page, 'EchoLink', 'Disconnect All');
  await expect(submit).toBeEnabled();
  await submit.press('Enter');
  await expect(confirm.getByRole('alert')).toContainText(/Operation state.*rejected/i);
  expect(rejects).toEqual([{ submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
    action: { action: 'disconnect_all', link_type: 'echolink' } }]);
});

test('Disconnect All submits once when the confirmation form is invoked again while pending', async ({ page }) => {
  const { operations, statusReady } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  let ownerReads = 0;
  await page.route('**' + statusPath, route => {
    ownerReads++;
    return route.fallback();
  });
  const inFlight = Promise.withResolvers();
  const complete = Promise.withResolvers();
  await page.route('**' + requestPath + '**', async route => {
    if (route.request().method() !== 'PUT') return route.fallback();
    inFlight.resolve();
    await complete.promise;
    return route.fallback();
  });
  await chooseAccountAction(page, 'EchoLink', 'Disconnect All');
  const dialog = page.getByRole('dialog', { name: 'Disconnect All', exact: true });
  const submit = dialog.getByRole('button', { name: 'Disconnect All', exact: true });
  await expect(submit).toBeEnabled();
  const readsBeforeSubmit = ownerReads;
  try {
    await submit.press('Enter');
    await inFlight.promise;
    await expect(submit).toBeDisabled();
    await submit.evaluate(button => button.form.requestSubmit());
  } finally {
    complete.resolve();
  }
  await expect(dialog.getByText(/Operation state.*Completed/i)).toBeVisible();
  expect(ownerReads).toBe(readsBeforeSubmit + 1);
  expect(operations).toHaveLength(1);
});

test('Disconnect All disables its confirmation when the last matching connection closes', async ({ page }) => {
  const { operations, statusReady, updateLink } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  await chooseAccountAction(page, 'EchoLink', 'Disconnect All');
  const dialog = page.getByRole('dialog', { name: 'Disconnect All', exact: true });
  const submit = dialog.getByRole('button', { name: 'Disconnect All', exact: true });
  await expect(submit).toBeEnabled();
  updateLink(accountId);
  updateLink('echo-permanent');
  await expect(submit).toBeDisabled();
  await expect(dialog.getByRole('alert')).toHaveText('No connected links.');
  await submit.press('Enter');
  expect(operations).toHaveLength(0);
  await page.keyboard.press('Escape');
  await expect(accountMenu(page.getByRole('main'), 'EchoLink')).toBeFocused();
});

test('AllStarLink validates node numbers and applies an explicitly chosen monitor mode', async ({ page }) => {
  const { operations, statusReady } = await installPortManagement(page, undefined, {
    connectionStatus: true, phoneAccount: false, allStarAccount: true,
  });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  await statusReady;
  await chooseAccountAction(page, 'AllStarLink', 'Connect Link');
  const dialog = page.getByRole('dialog', { name: 'Connect Link', exact: true });
  const number = dialog.getByRole('textbox', { name: 'Node number', exact: true });
  const submit = dialog.getByRole('button', { name: 'Connect Link', exact: true });
  await number.fill(echoParameter(echoNode));
  await submit.press('Enter');
  await expect(dialog.getByRole('alert')).toHaveText('Enter a valid node number for this account.');
  await expect(number).toHaveAttribute('aria-invalid', 'true');
  expect(operations).toHaveLength(0);

  await number.fill(allStarNode);
  await dialog.getByRole('combobox', { name: 'Operating mode', exact: true }).selectOption('monitor');
  await submit.press('Enter');
  await expect(dialog.getByText(/Completed/i)).toBeVisible();
  expect(operations.map(({ body }) => body.action)).toEqual([
    { action: 'connect', parameter: allStarNode, mode: 'monitor' },
  ]);
});

test('PhonePatch connects and disconnects one call through its account row', async ({ page }) => {
  const { operations, statusReady } = await installPortManagement(page, undefined, { outboundPhone: true, connectionStatus: true });
  await page.goto('/?view=configuration&task=accounts&port=' + portId);
  const trigger = accountMenu(page.getByRole('main'), 'Phone ?Patch');
  await trigger.press('Enter');
  await expect(menuItem(page, 'Disconnect All')).toBeDisabled();
  await expect(menuItem(page, 'Connect Permanent Link')).toHaveCount(0);
  await statusReady;
  const connect = menuItem(page, 'Connect Link');
  await expect(connect).toBeEnabled();
  await connect.press('Enter');

  const setup = page.getByRole('dialog', { name: /Connect Link/i });
  await setup.getByLabel('Phone number', { exact: true }).fill(fixtureDial);
  await setup.getByRole('button', { name: /^(Connect|Connect Link|Dial)$/i }).press('Enter');
  await expect(setup.getByText(/Completed/i)).toBeVisible();
  await page.keyboard.press('Escape');

  await chooseAccountAction(page, 'Phone ?Patch', 'Connections');
  const connections = page.getByRole('dialog', { name: /Connections/i });
  const outgoing = connections.getByRole('row').filter({ hasText: /Outgoing/i });
  await expect(outgoing).toHaveCount(1);
  await expect(connections).not.toContainText(fixtureOutgoingCall);
  const disconnect = outgoing.getByRole('button', { name: /Disconnect/ });
  await expect(disconnect).toBeEnabled();
  await expect(disconnect).toHaveAttribute('aria-haspopup', 'dialog');
  await disconnect.press('Enter');
  const confirm = page.getByRole('dialog', { name: /Disconnect/i });
  const endCall = confirm.getByRole('button', { name: 'Disconnect', exact: true });
  await expect(endCall).toBeEnabled();
  await endCall.press('Enter');
  await expect(confirm.getByText(/Completed/i)).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(outgoing).toHaveCount(0);

  expect(operations.map(({ create, body }) => ({ create, body }))).toEqual([
    { create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'phone_dial', parameter: fixtureDial } } },
    { create: '*', body: { submitted: true, targets: [portId], expected_active_revision: 'fixture-1',
      action: { action: 'phone_hangup', parameter: fixtureOutgoingCall } } },
  ]);
  expect(operations[0].path).not.toEqual(operations[1].path);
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
  await send.evaluate(button => {
    const form = button.form;
    form.noValidate = true;
    try { form.requestSubmit(button); }
    finally { form.noValidate = false; }
  });
  expect(operations).toHaveLength(0);
  const submissions = [() => digits.press('Enter'), () => send.click()];
  for (const [index, submit] of submissions.entries()) {
    await digits.fill(sequence);
    await submit();
    await expect.poll(() => operations.length).toBe(index + 1);
    await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
    await expect(main.getByRole('heading', { name: 'Last command response' })).toHaveCount(0);
    await expect(main.getByText('Remote reporting enabled', { exact: true })).toHaveCount(0);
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

test('Radio does not expose DTMF without an advertised text input and keeps rig control available', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { dtmf: true, dtmfDigits: false, rig: true });
  await page.goto('/?port=' + portId);
  const main = page.getByRole('main');
  await expect(main.getByRole('region', { name: 'Front panel', exact: true })).toBeVisible();
  await main.getByRole('spinbutton', { name: 'Frequency (MHz)' }).fill('145.575');
  await main.getByRole('button', { name: 'Set frequency and offset' }).press('Enter');
  await expect(main.getByText(/Operation state.*Completed/)).toBeVisible();
  await expect(main.getByRole('region', { name: 'DTMF', exact: true })).toHaveCount(0);
  await expect(main.getByRole('button', { name: 'Send DTMF', exact: true })).toHaveCount(0);
  expect(operations.map(({ body }) => body.action)).toEqual([
    { action: 'radio', operation: 'set_frequency', frequency_mhz: 145.575, offset_direction: 'simplex' },
  ]);
});

test('Radio keeps entered DTMF when the controller reply has no operation receipt', async ({ page }) => {
  await installPortManagement(page, undefined, { dtmf: true });
  const requestReceived = Promise.withResolvers();
  await page.route(url => url.pathname.startsWith(requestPath), route => {
    const request = route.request();
    if (request.method() !== 'PUT') return route.fallback();
    requestReceived.resolve(request.postDataJSON().configuration.action);
    return route.fulfill({ json: { _links: { self: link(new URL(request.url()).pathname) } } });
  });
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  const send = page.getByRole('button', { name: 'Send DTMF', exact: true });
  await digits.fill('*70#');
  await send.click();
  expect(await requestReceived.promise).toEqual({ action: 'execute_dtmf', digits: '*70#' });
  await expect(send).toBeEnabled();
  await expect(digits).toHaveValue('*70#');
  await expect(page.getByRole('region', { name: 'DTMF', exact: true }).getByText(/Operation state/)).toHaveCount(0);
});

test('Radio retries busy DTMF submissions using the same operation without a warning', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { dtmf: true });
  const writes = [];
  const retrying = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route(url => url.pathname.startsWith(requestPath), async route => {
    const request = route.request();
    if (request.method() !== 'PUT') return route.fallback();
    writes.push([new URL(request.url()).pathname, request.headers()['if-none-match'], request.postDataJSON()]);
    if (writes.length === 1) return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    retrying.resolve();
    await release.promise;
    return route.fallback();
  });
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  const send = page.getByRole('button', { name: 'Send DTMF', exact: true });
  try {
    await digits.fill('*70#');
    await digits.press('Enter');
    await retrying.promise;
    await expect(digits).toHaveValue('*70#');
    await expect(send).toHaveAttribute('aria-disabled', 'true');
    const panel = page.getByRole('region', { name: 'DTMF', exact: true });
    await expect(panel.getByRole('alert')).toHaveCount(0);
  } finally {
    release.resolve();
  }
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  await expect(digits).toHaveValue('');
  expect(writes).toEqual([writes[0], writes[0]]);
  expect(operations).toHaveLength(1);
});

test('Radio keeps unsent DTMF when the active owner changed', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page, undefined, { dtmf: true });
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  await digits.fill('*806#');
  updateOwner({ revision: 2, generation: 4 });
  await digits.press('Enter');
  const panel = page.getByRole('region', { name: 'DTMF', exact: true });
  await expect(panel.getByRole('alert')).toContainText('the active configuration changed');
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
  await page.evaluate(() => {
    document.documentElement.dataset.dtmfTestPage = 'original';
    const target = new URL(location.href);
    target.searchParams.set('view', 'diagnostics');
    history.pushState({}, '', target);
    dispatchEvent(new PopStateEvent('popstate'));
  });
  await descriptor;
  await expect(page.getByRole('heading', { level: 1, name: 'Diagnostics' })).toBeVisible();
  await expect(page.locator('html')).toHaveAttribute('data-dtmf-test-page', 'original');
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

test('Radio cancels pending DTMF before submission when leaving the selected port', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { dtmf: true });
  const checkingOwner = Promise.withResolvers();
  const release = Promise.withResolvers();
  let holdOwner = false;
  let ownerReads = 0;
  await page.route('**' + portStatusPath, async route => {
    ownerReads++;
    if (holdOwner) {
      holdOwner = false;
      checkingOwner.resolve();
      await release.promise;
    }
    await route.fallback();
  });
  await page.goto('/?port=' + portId);
  const digits = page.getByRole('textbox', { name: 'DTMF sequence', exact: true });
  await digits.fill('*70#');
  const initialReads = ownerReads;
  holdOwner = true;
  try {
    await digits.press('Enter');
    await checkingOwner.promise;
    const send = page.getByRole('button', { name: 'Send DTMF', exact: true });
    await expect(send).toHaveAttribute('aria-disabled', 'true');
    await send.evaluate(button => button.form.requestSubmit());
    expect(ownerReads).toBe(initialReads + 1);
    const canceled = page.waitForEvent('requestfailed', request => new URL(request.url()).pathname === portStatusPath);
    await page.evaluate(() => {
      history.pushState({}, '', '/');
      dispatchEvent(new PopStateEvent('popstate'));
    });
    await expect(digits).toHaveCount(0);
    await canceled;
    expect(operations).toHaveLength(0);
  } finally {
    release.resolve();
  }
  await expect(page.getByRole('alert')).toHaveCount(0);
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

test('a fixed FM remote rig can tune with an offset but offers no mode control', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { rig: true,
    rigModel: { frequency: true, mode: false, modes: ['FM'], offset: true },
  });
  await page.goto('/?port=' + portId);
  await page.getByRole('spinbutton', { name: 'Frequency (MHz)' }).fill('445.975');
  await expect(page.getByRole('combobox', { name: 'Operating mode' })).toHaveCount(0);
  await page.getByRole('combobox', { name: 'Offset direction' }).selectOption('plus');
  await page.getByRole('button', { name: 'Set frequency and offset' }).click();
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  expect(operations.map(row => row.body)).toEqual([
    { action: { action: 'radio', operation: 'set_frequency', frequency_mhz: 445.975, offset_direction: 'plus' },
      submitted: true, targets: [portId], expected_active_revision: 'fixture-1' },
  ]);
});

test('a simplex-only rig offers tuning and only jointly permitted modes', async ({ page }) => {
  const { operations } = await installPortManagement(page, undefined, { rig: true,
    rigModel: { frequency: true, mode: true, modes: ['AM', 'FM', 'USB'], offset: false },
  });
  await page.goto('/?port=' + portId);
  await page.getByRole('spinbutton', { name: 'Frequency (MHz)' }).fill('145.575');
  await expect(page.getByRole('combobox', { name: 'Offset direction' })).toHaveCount(0);
  await expect(page.getByRole('combobox', { name: 'Operating mode' }).locator('option')).toHaveText(['AM', 'USB']);
  await page.getByRole('button', { name: 'Set frequency', exact: true }).click();
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  expect(operations[0].body.action).toEqual({
    action: 'radio', operation: 'set_frequency', frequency_mhz: 145.575, offset_direction: 'simplex',
  });
});

test('a remote rig rejects a stale tuning action and refreshes its owner before retrying', async ({ page }) => {
  const { operations, updateOwner } = await installPortManagement(page, undefined, { rig: true });
  await page.goto('/?port=' + portId);
  const frequency = page.getByRole('spinbutton', { name: 'Frequency (MHz)' });
  const tune = page.getByRole('button', { name: 'Set frequency and offset' });
  await frequency.fill('145.575');
  updateOwner({ revision: 2, generation: 4 });
  await tune.click();
  await expect(page.getByRole('alert').filter({ hasText: /active configuration changed/ })).toBeVisible();
  await expect(frequency).toHaveValue('145.575');
  expect(operations).toHaveLength(0);
  await tune.press('Enter');
  await expect(page.getByText(/Operation state.*Completed/)).toBeVisible();
  expect(operations).toHaveLength(1);
  expect(operations[0].body.expected_active_revision).toBe('fixture-2');
});

test('rig controls honor the model mode list when there are no separate mode limits', async ({ page }) => {
  await installPortManagement(page, undefined, { rig: true,
    rigModel: { frequency: true, mode: true, modes: ['FM', 'LSB'], offset: false },
  });
  await page.route('**/effective-limits/', route => route.fulfill({ json: { effective: {} } }));
  await page.goto('/?port=' + portId);
  await expect(page.getByRole('combobox', { name: 'Operating mode' }).locator('option')).toHaveText(['FM', 'LSB']);
  await expect(page.getByRole('button', { name: 'Set frequency', exact: true })).toBeVisible();
});

test('the first port starts from the advertised simplex profile and can use SA818 timing', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: false, factoryProfiles: publishedFactoryProfiles });
  await page.goto('/');
  await page.getByRole('button', { name: 'Set Up Port', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
  const profile = dialog.getByRole('combobox', { name: 'Radio setup profile', exact: true });
  await expect(profile.locator('option:checked')).toHaveText('Simplex');
  await profile.selectOption({ label: 'SA818 simplex' });
  const britishEnglish = await page.evaluate(() =>
    new Intl.DisplayNames(undefined, { type: 'language', languageDisplay: 'standard' }).of('en-GB'));
  await dialog.getByRole('combobox', { name: 'Language', exact: true }).selectOption({ label: britishEnglish });
  await dialog.getByRole('textbox', { name: 'Port ID', exact: true }).fill('field-radio');
  await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Field radio');
  await dialog.getByRole('button', { name: 'Create port', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
    body: { key: 'field-radio', configuration: { name: 'Field radio', inherit_from: 'site', language: 'en-GB', factory_profile: 'sa818-simplex', enabled: true } } }]);
});

test('Add Port can leave the controller to choose the factory profile', async ({ page }) => {
  const calls = await installAuthoring(page, { multiport: true, factoryProfiles: [...publishedFactoryProfiles, 'network-hub', 'radioless'] });
  await page.goto('/');
  await page.getByRole('button', { name: 'Add Port', exact: true }).press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add port', exact: true });
  const profile = dialog.getByRole('combobox', { name: 'Radio setup profile', exact: true });
  await expect(profile.locator('option:checked')).toHaveText('Simplex');
  await expect(profile.getByRole('option', { name: 'Network Hub', exact: true })).toHaveCount(1);
  await profile.selectOption({ label: 'Repeater' });
  await expect(profile.locator('option:checked')).toHaveText('Repeater');
  await profile.selectOption({ label: 'radioless' });
  await expect(profile.locator('option:checked')).toHaveText('radioless');
  await profile.selectOption({ label: 'Choose an option' });
  await expect(profile).toHaveValue('');
  await dialog.getByRole('textbox', { name: 'Key', exact: true }).fill('field-radio');
  await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Field radio');
  await dialog.getByRole('button', { name: 'Create member', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
    body: { key: 'field-radio', configuration: { name: 'Field radio', inherit_from: 'site' } } }]);
});

for (const [multiport, action, title, idLabel, createLabel] of [
  [false, 'Set Up Port', 'Set Up Port', 'Port ID', 'Create port'],
  [true, 'Add Port', 'Add port', 'Key', 'Create member'],
]) {
  test(action + ' can create a Network Hub without hardware commissioning', async ({ page }) => {
    const calls = await installAuthoring(page, { multiport, configuredPort: multiport, commissioning: true,
      factoryProfiles: [...publishedFactoryProfiles, 'network-hub'], interfaceTxAssignments: true,
      interfaceGains: { backend: 'network_hub' } });
    await page.goto('/');
    await page.getByRole('button', { name: action, exact: true }).press('Enter');
    const dialog = page.getByRole('dialog', { name: title, exact: true });
    const hub = dialog.getByRole('button', { name: 'Network Hub', exact: true });
    await expect(hub).toBeVisible();
    await expect(dialog.getByRole('heading', { name: 'Identify the port', exact: true })).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(hub).toBeFocused();
    await page.keyboard.press('Enter');
    await expect(dialog.getByRole('heading', { name: 'Network Hub', exact: true })).toBeFocused();
    await expect(dialog.getByRole('combobox', { name: 'Radio setup profile', exact: true })).toHaveCount(0);
    await dialog.getByRole('textbox', { name: idLabel, exact: true }).fill('conference');
    await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Conference');
    await dialog.getByRole('button', { name: createLabel, exact: true }).press('Enter');
    await expect(dialog).toHaveCount(0);
    expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
      body: { key: 'conference', configuration: { name: 'Conference', inherit_from: 'site', factory_profile: 'network-hub',
        ...(!multiport && { enabled: true }) } } }]);
    await page.goto('/?view=configuration&port=' + portId);
    const panel = await openConfigurationTask(page, 'Radio & Audio', 'Interface');
    await expect(panel.getByRole('combobox', { name: 'Backend', exact: true }).locator('option:checked')).toHaveText('Network Hub');
  });
}

for (const topology of ['simplex', 'repeater']) {
  test('a common USB ' + topology + ' choice reaches port creation', async ({ page }) => {
    const calls = await installAuthoring(page, { multiport: false, factoryProfiles: publishedFactoryProfiles });
    await page.goto('/');
    await page.getByRole('button', { name: 'Set Up Port', exact: true }).press('Enter');
    const dialog = page.getByRole('dialog', { name: 'Set Up Port', exact: true });
    const profile = dialog.getByRole('combobox', { name: 'Radio setup profile', exact: true });
    await profile.selectOption({ label: 'USB radio interface ' + topology + ' (RIM, URI)' });
    await dialog.getByRole('textbox', { name: 'Port ID', exact: true }).fill('field-radio');
    await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill('Field radio');
    await dialog.getByRole('button', { name: 'Create port', exact: true }).press('Enter');
    await expect(dialog).toHaveCount(0);
    expect(calls).toEqual([{ method: 'POST', pathname: portsPath, etag: '"fixture-1"',
      body: { key: 'field-radio', configuration: { name: 'Field radio', inherit_from: 'site', factory_profile: 'usb-' + topology, enabled: true } } }]);
  });
}

test('site reset stages advertised factory defaults on an existing site', async ({ page }) => {
  const calls = await installAuthoring(page, { generalRadio: true, factoryRadio: { duplex_mode: 'full' } });
  await page.goto('/?view=configuration');
  const duplex = page.getByRole('combobox', { name: 'Duplex mode', exact: true });
  const reset = page.getByRole('button', { name: 'Reset to Defaults', exact: true });
  await expect(duplex.locator('option:checked')).toHaveText('Half duplex');
  await reset.press('Enter');
  await expect(duplex.locator('option:checked')).toHaveText('Full duplex');
  expect(calls).toHaveLength(0);
  await page.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => calls).toEqual([{ method: 'PATCH', pathname: radioPath, etag: '"fixture-1"',
    body: [{ op: 'replace', path: '/configuration/duplex_mode', value: 'full' }] }]);
});
