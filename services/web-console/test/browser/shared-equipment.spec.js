import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { setField } from '../../src/configuration/authoring.js';
import { homeActionName, installFixture, openConfigurationTask, openNavigationPage, port } from './fixture.js';

const api = '/api/v1';
const site = api + '/configuration/site/';
const selected = api + '/configuration/ports/' + port + '/';
const health = api + '/openapi.json';
const link = href => ({ href });
const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const resourceSchema = (title, properties) => ({ type: 'object', title, required: ['configuration'],
  properties: { configuration: { type: 'object', additionalProperties: false, properties } } });
const writable = {
  parameters: [{ name: 'If-Match', in: 'header', required: true }],
  requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
};
function profile(name, schema) {
  const profile = api + '/profiles/' + name + '/';
  const description = api + '/schemas/' + name + '/';
  return { relation: link(profile), resources: {
    [profile]: { profile: name, _links: { describedby: link(description) } },
    [description]: schema,
  } };
}

test('Station Equipment keeps port context while opening the shared input collection and port alarms', async ({ page }) => {
  const input = site + 'inputs/';
  const siteAlarms = site + 'alarms/';
  const portAlarms = selected + 'alarms/';
  const requests = [];
  await installFixture(page, { resources: {
    [site]: { configuration: { name: 'River County Radio' }, _links: {
      'rpt:inputs': link(input), 'rpt:alarms': link(siteAlarms), 'rpt:devices': link(site + 'devices/'),
    } },
    [selected]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' },
      _links: { 'rpt:alarms': link(portAlarms) } },
  } });
  await page.route('**/configuration/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (![input, siteAlarms, portAlarms].includes(path)) return route.fallback();
    requests.push(path);
    return route.fulfill({ json: { configuration: {}, _links: { self: link(path) } } });
  });
  await page.goto('/?view=configuration&port=' + port);
  await expect(page.getByRole('navigation').getByRole('button', { name: 'Equipment', exact: true })).toHaveCount(0);
  const panel = await openNavigationPage(page, 'Station', 'Equipment', 'Inputs', 'Inputs');
  await expect(panel.getByRole('heading', { name: 'Inputs', exact: true, level: 2 })).toBeVisible();
  await expect.poll(() => requests).toEqual([input]);
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
  await openNavigationPage(page, 'Station', 'Equipment', 'Alarms');
  await expect(panel.getByRole('heading', { name: 'Alarms', exact: true })).toBeVisible();
  await expect.poll(() => requests).toEqual([input, portAlarms]);
});

async function installDeviceSettings(page, serialDevice = '/dev/ttyUSB0') {
  const devices = site + 'devices/';
  const serial = devices + 'adecd507-027c-4d8c-9fc7-a4e5c3ad3de6/';
  const parallelMember = devices + 'f470ecc7-ebe4-4598-abb2-72efa089bbc1/';
  const createSchema = api + '/schemas/device-collection-create/';
  const schema = resourceSchema('device', $defs.device.properties);
  const serialProfile = profile('device', schema);
  const discovered = [
    { type: 'parallel', device: '/dev/parport0', name: 'Parallel port 0', available: true,
      pins: [{ pin: '4', directions: ['output'] }] },
    { type: 'sound_chip_gpio', device: 'usb:board-a', name: 'Radio audio GPIO', available: true,
      pins: [{ pin: '1', directions: ['input', 'output'] }] },
  ];
  const writes = [];
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'), describedby: link(health) } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:devices': link(devices) } },
    [createSchema]: { ...schema, title: 'device-collection-create',
      properties: { ...schema.properties, key: { type: 'string' } }, required: ['configuration', 'key'] },
    ...serialProfile.resources,
    [health]: { servers: [{ url: api }], paths: {
      '/configuration/site/devices/': { get: {}, post: { ...writable, requestBody: { content: {
        'application/hal+json': { schema: { $ref: createSchema } },
      } } } },
      '/configuration/site/devices/{member}/': { get: {}, patch: writable },
    } },
  } });
  await page.route('**' + serial, route => route.fulfill({ headers: { ETag: '"serial-1"' }, json: {
    key: 'serial-legacy', configuration: { type: 'serial', device: serialDevice, baud: 9600 },
    _links: { self: link(serial), profile: serialProfile.relation },
  } }));
  await page.route('**' + parallelMember, route => route.fulfill({ headers: { ETag: '"parallel-2"' }, json: {
    ...writes.at(-1), _links: { self: link(parallelMember), profile: serialProfile.relation },
  } }));
  await page.route('**' + devices, route => {
    if (route.request().method() === 'POST') {
      writes.push(route.request().postDataJSON());
      return route.fulfill({ status: 201, headers: { Location: parallelMember }, json: { desired_revision: 'device-2' } });
    }
    return route.fulfill({ headers: { ETag: '"device-' + (writes.length + 1) + '"' }, json: { discovered,
      _links: { self: link(devices), item: [link(serial), ...(writes.length ? [link(parallelMember)] : [])] } } });
  });
  return { devices, parallelMember, writes };
}

test('Device Settings lists discovered and disconnected devices and opens device-specific editors', async ({ page }) => {
  const { parallelMember, writes } = await installDeviceSettings(page);
  await page.goto('/?view=configuration&task=devices');
  const panel = page.getByRole('main').locator('.workspace-page');
  const table = panel.getByRole('table', { name: 'Device Settings' });
  const parallel = table.getByRole('row').filter({ hasText: 'Parallel port 0' });
  const unplugged = table.getByRole('row').filter({ hasText: '/dev/ttyUSB0' });
  const gpio = table.getByRole('row').filter({ hasText: 'Radio audio GPIO' });
  await expect(unplugged).toContainText('Unavailable');
  const serialButton = unplugged.getByRole('button', { name: homeActionName('/dev/ttyUSB0', 'Configure') });
  await expect(serialButton).not.toHaveAttribute('aria-haspopup', 'menu');
  await serialButton.press('Enter');
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('group', { name: 'Configuration', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('spinbutton', { name: 'Baud rate' })).toHaveValue('9600');
  await expect(dialog.getByRole('spinbutton', { name: 'Base address' })).toHaveCount(0);
  const parity = dialog.getByRole('combobox', { name: 'Parity', exact: true });
  await expect(parity.getByRole('option', { name: 'Mark', exact: true })).toHaveCount(1);
  await expect(parity.getByRole('option', { name: 'Space', exact: true })).toHaveCount(1);
  await expect(dialog.getByRole('combobox', { name: 'Stop bits', exact: true }).getByRole('option', { name: '1.5', exact: true })).toHaveCount(1);
  await dialog.getByRole('button', { name: 'Discard', exact: true }).click();

  await expect(serialButton).toBeFocused();
  await gpio.getByRole('button', { name: homeActionName('Radio audio GPIO', 'Configure') }).press('Enter');
  await expect(dialog.getByRole('combobox', { name: 'Wiring profile', exact: true })).toBeVisible();
  await expect(dialog.getByRole('spinbutton', { name: 'Clip LED pin', exact: true })).toBeVisible();
  await expect(dialog.getByRole('spinbutton', { name: 'Baud rate' })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Discard', exact: true }).click();

  const parallelButton = parallel.getByRole('button', { name: homeActionName('Parallel port 0', 'Configure') });
  await parallelButton.press('Enter');
  await expect(dialog.getByRole('spinbutton', { name: 'Baud rate' })).toHaveCount(0);
  await dialog.getByRole('spinbutton', { name: 'Base address', exact: true }).fill('632');
  const readback = page.waitForResponse(response => new URL(response.url()).pathname === parallelMember && response.ok());
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  await readback;
  expect(writes).toHaveLength(1);
  expect(writes[0].configuration).toEqual({ type: 'parallel', device: '/dev/parport0', base_address: 632 });

  await parallelButton.press('Enter');
  await expect(dialog.getByRole('spinbutton', { name: 'Base address', exact: true })).toHaveValue('632');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(writes).toHaveLength(1);
});

test('Device Settings opens a disconnected serial device with a generic label for an opaque selector', async ({ page }) => {
  const serialDevice = '/dev/serial/by-id/usb-USB_UART_25d5813b-610c-46e9-9a28-3793292f2b4c-if00-port0';
  await installDeviceSettings(page, serialDevice);
  await page.goto('/?view=configuration&task=devices');
  const table = page.getByRole('table', { name: 'Device Settings', exact: true });
  const row = table.getByRole('row').filter({ has: page.getByRole('rowheader', { name: 'Device', exact: true }) });
  await expect(row).toContainText('Serial');
  await expect(row).toContainText('Unavailable');

  const configure = row.getByRole('button', { name: homeActionName('Device', 'Configure') });
  await configure.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Configure \u2068Device Settings\u2069', exact: true });
  await expect(dialog.getByRole('spinbutton', { name: 'Baud rate' })).toHaveValue('9600');
  await dialog.getByRole('button', { name: 'Discard', exact: true }).click();
  await expect(configure).toBeFocused();
});

test('leaving Device Settings discards an unsaved device draft before returning', async ({ page }) => {
  const { devices } = await installDeviceSettings(page);
  const writes = [];
  page.on('request', request => {
    if (request.method() !== 'GET' && new URL(request.url()).pathname.startsWith(devices)) writes.push(request.method());
  });
  await page.goto('/');
  const panel = await openNavigationPage(page, 'Controller Settings', 'Device Settings');
  const table = panel.getByRole('table', { name: 'Device Settings' });
  const configure = table.getByRole('button', { name: homeActionName('/dev/ttyUSB0', 'Configure') });
  const dialog = page.getByRole('dialog');
  const baud = dialog.getByRole('spinbutton', { name: 'Baud rate', exact: true });
  await configure.press('Enter');
  await expect(baud).toHaveValue('9600');
  await baud.fill('19200');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();

  await page.goBack();
  await expect(page.getByRole('heading', { name: 'Application Settings', exact: true })).toBeVisible();
  await expect(dialog).toHaveCount(0);
  await page.goForward();
  await expect(table).toBeVisible();
  await expect(dialog).toHaveCount(0);
  await configure.press('Enter');
  await expect(baud).toHaveValue('9600');
  expect(writes).toEqual([]);
});

test('Device Settings retains known devices when discovery fails after creating settings', async ({ page }) => {
  const { devices, writes } = await installDeviceSettings(page);
  let recovered = false;
  await page.route('**' + devices, route => {
    if (!recovered && writes.length && route.request().method() === 'GET') {
      return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    }
    return route.fallback();
  });
  await page.goto('/?view=configuration&task=devices');
  const panel = page.getByRole('main').locator('.workspace-page');
  const table = panel.getByRole('table', { name: 'Device Settings' });
  const parallel = table.getByRole('row').filter({ hasText: 'Parallel port 0' });
  const configure = parallel.getByRole('button', { name: homeActionName('Parallel port 0', 'Configure') });
  await configure.press('Enter');
  const dialog = page.getByRole('dialog');
  const address = dialog.getByRole('spinbutton', { name: 'Base address', exact: true });
  await address.fill('632');
  await dialog.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect(dialog).toHaveCount(0);
  const error = panel.getByRole('alert').filter({ hasText: 'The controller request failed.' });
  await expect(error).toBeVisible();
  await expect(parallel).toBeVisible();
  await expect(table.getByRole('row').filter({ hasText: '/dev/ttyUSB0' })).toContainText('Unavailable');
  expect(writes).toHaveLength(1);

  recovered = true;
  await page.reload();
  await configure.press('Enter');
  await expect(address).toHaveValue('632');
  await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
  expect(writes).toHaveLength(1);
});

test('Device Settings reports an empty discovery result without offering configuration actions', async ({ page }) => {
  const devices = site + 'devices/';
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), describedby: link(health) } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:devices': link(devices) } },
    [devices]: { discovered: [], configuration: { members: [] }, _links: { self: link(devices), item: [] } },
    [health]: { servers: [{ url: api }], paths: { '/configuration/site/devices/': { get: {} } } },
  } });
  await page.goto('/?view=configuration&task=devices');
  const panel = page.getByRole('main').locator('.workspace-page');
  await expect(panel.getByRole('heading', { name: 'Device Settings', exact: true, level: 2 })).toBeVisible();
  await expect(panel.getByText('No devices found.', { exact: true })).toBeVisible();
  await expect(panel.getByRole('button', { name: /Configure/ })).toHaveCount(0);
  await expect(panel.getByRole('dialog')).toHaveCount(0);
});

test('General Settings groups transmit timing and edits activity indication with one save action', async ({ page }) => {
  const signaling = selected + 'tx-signaling/';
  const telemetry = selected + 'telemetry/settings/';
  const effectiveTelemetry = api + '/effective/ports/' + port + '/telemetry/settings/';
  const signalingProfile = profile('tx-signaling', resourceSchema('TX signaling', {
    ptt: { type: 'object', properties: { timing: { type: 'object', properties: {
      hang_ms: { type: 'integer' }, settle_ms: { type: 'integer' },
    } } } },
    ctcss: { type: 'object', properties: { timing: { type: 'object', properties: { hang_ms: { type: 'integer' } } } } },
  }));
  const telemetryProfile = profile('telemetry-settings', resourceSchema('Telemetry settings', {
    duck_db: { type: 'number', default: -20 },
    courtesy_level_db: { type: 'integer', minimum: -60, maximum: 0, default: -24 },
    courtesy_tone: { type: 'object', properties: { sequence: { type: 'string' } } },
    timing: { type: 'object', properties: { courtesy_delay_ms: { type: 'integer', default: 640 }, clock_format: { type: 'integer' } } },
    activity_indicator: { type: 'object', properties: {
      mode: { type: 'string', enum: ['tone', 'silent', 'disabled'], default: 'tone' },
      frequency_hz: { type: 'integer', minimum: 1, maximum: 23999, default: 880 },
      timing: { type: 'object', properties: { interval_ms: { type: 'integer', minimum: 61, default: 1000 } } },
    } },
  }));
  const telemetryConfiguration = {
    duck_db: -20,
    timing: { courtesy_delay_ms: 640, clock_format: 12 },
    courtesy_tone: { sequence: '330/50, 500/50, 660/50' },
    activity_indicator: { mode: 'tone', frequency_hz: 880, timing: { interval_ms: 1000 } },
  };
  const saved = [];
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'), describedby: link(health) } },
    [selected]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' },
      _links: { 'rpt:tx-signaling': link(signaling), 'rpt:telemetry-settings': link(telemetry) } },
    [effectiveTelemetry]: { effective: { ...telemetryConfiguration, courtesy_level_db: -24 } },
    ...signalingProfile.resources, ...telemetryProfile.resources,
    [health]: { servers: [{ url: api }], paths: {
      '/configuration/ports/{port}/tx-signaling/': { get: {}, patch: writable },
      '/configuration/ports/{port}/telemetry/settings/': { get: {}, patch: writable },
    } },
  } });
  for (const [href, profile, configuration] of [
    [signaling, signalingProfile, { ptt: { timing: { hang_ms: 300, settle_ms: 60 } }, ctcss: { timing: { hang_ms: 100 } } }],
    [telemetry, telemetryProfile, telemetryConfiguration],
  ]) {
    await page.route('**' + href, route => {
      if (route.request().method() === 'PATCH') {
        saved.push({ href, patch: route.request().postDataJSON() });
        return route.fulfill({ status: 202, json: { desired_revision: 'timing-' + (saved.length + 1) } });
      }
      return route.fulfill({ headers: { ETag: '"timing-1"' }, json: { configuration,
        _links: { self: link(href), profile: profile.relation, ...(href === telemetry && { 'rpt:effective': link(effectiveTelemetry) }) } } });
    });
  }
  await page.goto('/?view=configuration&port=' + port);
  const main = page.getByRole('main');
  const tx = main.getByRole('spinbutton', { name: 'PTT hangtime (ms)' });
  const encode = main.getByRole('spinbutton', { name: 'CTCSS encode hangtime (ms)' });
  const courtesy = main.getByRole('spinbutton', { name: 'Courtesy delay (ms)' });
  const courtesyLevel = main.getByRole('spinbutton', { name: 'Default courtesy tone level (dB)' });
  const defaultTone = main.getByRole('group', { name: 'Default courtesy tone', exact: true });
  const duck = main.getByRole('spinbutton', { name: /duck/i });
  const activity = main.getByRole('group', { name: 'Activity indicator', exact: true });
  const mode = activity.getByRole('combobox', { name: /Mode/i });
  const frequency = activity.getByRole('spinbutton', { name: 'Frequency (Hz)' });
  const interval = activity.getByRole('spinbutton', { name: 'Interval (ms)' });
  await expect(tx).toHaveValue('300');
  await expect(encode).toHaveValue('100');
  await expect(courtesy).toHaveValue('640');
  await expect(courtesyLevel).toHaveValue('-24');
  await expect(defaultTone.getByRole('textbox', { name: 'Sequence' })).toHaveValue('330/50, 500/50, 660/50');
  await expect(frequency).toHaveValue('880');
  await expect(interval).toHaveValue('1000');
  await expect(mode.getByRole('option', { name: 'Silent (keep PTT keyed)' })).toBeAttached();
  await expect(mode.getByRole('option', { name: 'Disabled (release PTT)' })).toBeAttached();
  const before = async (first, second) => first.evaluate((element, next) =>
    Boolean(element.compareDocumentPosition(next) & Node.DOCUMENT_POSITION_FOLLOWING), await second.elementHandle());
  expect(await before(encode, courtesy)).toBe(true);
  expect(await before(courtesy, courtesyLevel)).toBe(true);
  expect(await before(courtesyLevel, duck)).toBe(true);
  expect(await before(courtesy, activity)).toBe(true);
  const button = main.getByRole('button', { name: 'Save', exact: true });
  await expect(button).toHaveCount(1);
  await tx.fill('400');
  await encode.fill('200');
  await courtesy.fill('180');
  await courtesyLevel.fill('-28');
  await defaultTone.getByRole('combobox', { name: 'Tone preset' }).selectOption({ label: 'Yellow Jacket' });
  await defaultTone.getByRole('combobox', { name: 'Tone preset' }).selectOption({ label: 'Beep' });
  await expect(defaultTone.getByRole('textbox', { name: 'Sequence' })).toHaveValue('880/100');
  await mode.selectOption({ label: 'Silent (keep PTT keyed)' });
  await frequency.fill('900');
  await interval.fill('750');
  await button.click();
  await expect.poll(() => saved).toEqual([
    { href: signaling, patch: [
      { op: 'replace', path: '/configuration/ctcss/timing/hang_ms', value: 200 },
      { op: 'replace', path: '/configuration/ptt/timing/hang_ms', value: 400 },
    ] },
    { href: telemetry, patch: [
      { op: 'replace', path: '/configuration/activity_indicator/frequency_hz', value: 900 },
      { op: 'replace', path: '/configuration/activity_indicator/mode', value: 'silent' },
      { op: 'replace', path: '/configuration/activity_indicator/timing/interval_ms', value: 750 },
      { op: 'add', path: '/configuration/courtesy_level_db', value: -28 },
      { op: 'replace', path: '/configuration/courtesy_tone/sequence', value: '880/100' },
      { op: 'replace', path: '/configuration/timing/courtesy_delay_ms', value: 180 },
    ] },
  ]);
  await page.route('**' + effectiveTelemetry, route => route.fulfill({ json: { effective: telemetryConfiguration } }));
  await page.reload();
  await expect(defaultTone.getByRole('button', { name: 'Preview tone', exact: true })).toBeEnabled();
  await page.goto('/?view=configuration&task=tx-signaling&port=' + port);
  await expect(main.getByRole('spinbutton', { name: /hang/i })).toHaveCount(0);
  await expect(main.getByRole('spinbutton', { name: /settle/i }).first()).toBeVisible();
});

test('shared input editor saves device pins and access rules using exact port keys', async ({ page }) => {
  const devices = site + 'devices/';
  const inputs = site + 'inputs/';
  const item = inputs + 'd0584555-02f0-43ff-a651-32a0b56f14cc/';
  const otherPort = 'd668d486-c0d6-4a82-a2a2-30f1d7d2c3c4';
  const other = selected.replace(port, otherPort);
  const ports = api + '/configuration/ports/';
  const { source, allow_ports, deny_ports } = $defs.input.properties;
  const member = profile('input', {
    ...resourceSchema('input', { source, allow_ports, deny_ports }),
    $defs: { inputSource: $defs.inputSource, nodeName: $defs.nodeName },
  });
  const writes = [];
  let configuration = {
    source: { type: 'parallel', device: '/dev/parport0', pin: '10' }, allow_ports: ['two-METERS / north', 'retired-port'],
    deny_ports: [],
  };
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(ports), describedby: link(health) } },
    [ports]: { _links: { item: [link(selected), link(other)] } },
    [selected]: { id: port, key: 'two-METERS / north', configuration: { name: 'Main repeater' } },
    [other]: { id: otherPort, key: 'uhf-West', configuration: { name: 'Auxiliary' } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:inputs': link(inputs), 'rpt:devices': link(devices) } },
    [inputs]: { _links: { item: [link(item)] } },
    [devices]: { discovered: [
      { name: 'Expansion port', type: 'parallel', device: '/dev/parport0', pins: [
        { pin: '4', directions: ['output'] }, { pin: '10', label: 'Status', directions: ['input'] },
        { pin: '12', label: 'Paper end', directions: ['input'] },
      ] },
    ] },
    ...member.resources,
    [health]: { servers: [{ url: api }], paths: { '/configuration/site/inputs/{member}/': { get: {}, patch: writable } } },
  } });
  await page.route('**' + item, route => {
    if (route.request().method() === 'PATCH') {
      const patch = route.request().postDataJSON();
      writes.push(patch);
      for (const { op, path, value } of patch) {
        configuration = setField(configuration, path.split('/').slice(2), op === 'remove' ? undefined : value);
      }
      return route.fulfill({ status: 202, json: { desired_revision: 'input-' + (writes.length + 1) } });
    }
    return route.fulfill({ headers: { ETag: '"equipment-' + (writes.length + 1) + '"' },
      json: { key: 'door', configuration, _links: { self: link(item), profile: member.relation } } });
  });
  await page.goto('/?view=configuration&task=inputs&port=' + port);
  const panel = page.getByRole('main').locator('.workspace-page');
  await panel.getByRole('button', { name: /Edit .*door/ }).click();
  const dialog = page.getByRole('dialog');
  const allowed = dialog.getByRole('group', { name: 'Allowed ports', exact: true });
  const denied = dialog.getByRole('group', { name: 'Denied ports', exact: true });
  const main = allowed.getByRole('checkbox', { name: 'Main repeater' });
  await expect(main).toBeChecked();
  const removeUnavailable = allowed.getByRole('button', { name: 'Remove unavailable port selections', exact: true });
  await removeUnavailable.press('Enter');
  await expect(removeUnavailable).toHaveCount(0);
  await expect(main).toBeChecked();
  await main.uncheck();
  await expect(main).not.toBeChecked();
  await main.check();
  await expect(dialog.getByText('two-METERS / north')).toHaveCount(0);
  const device = dialog.getByRole('combobox', { name: 'Device', exact: true });
  const pins = dialog.getByRole('combobox', { name: 'Pin', exact: true });
  await expect(pins.getByRole('option', { name: '4', exact: true })).toHaveCount(0);
  await device.selectOption('');
  await expect(pins).toHaveCount(0);
  await device.selectOption({ label: 'Expansion port' });
  await expect(pins).toHaveValue('');
  expect(writes).toHaveLength(0);
  await pins.selectOption('12');
  await denied.getByRole('checkbox', { name: 'Auxiliary' }).check();
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes).toEqual([[
    { op: 'remove', path: '/configuration/allow_ports/1' },
    { op: 'add', path: '/configuration/deny_ports/0', value: 'uhf-West' },
    { op: 'replace', path: '/configuration/source/pin', value: '12' },
  ]]);

  await expect(device).toBeEnabled();
  await expect(pins).toHaveValue('12');
  await device.selectOption('');
  await expect(pins).toHaveCount(0);
  const refreshed = page.waitForResponse(response => new URL(response.url()).pathname === item
    && response.request().method() === 'GET' && response.headers().etag === '"equipment-3"');
  const save = dialog.getByRole('button', { name: 'Save', exact: true });
  await save.press('Enter');
  await refreshed;
  await expect(save).toBeDisabled();
  await expect(device).toHaveValue('');
  await expect(main).toBeChecked();
  await expect(denied.getByRole('checkbox', { name: 'Auxiliary' })).toBeChecked();
  expect(writes.slice(1)).toEqual([[{ op: 'remove', path: '/configuration/source' }]]);
});

test('a port alarm override changes only edited fields, leaving the site alarm intact', async ({ page }) => {
  const alarms = site + 'alarms/';
  const portAlarms = selected + 'alarms/';
  const effectiveAlarms = portAlarms.replace('/configuration/', '/effective/');
  const id = '2bf6ea08-e9ef-41a5-89fd-9ef18eff3b93';
  const siteAlarm = alarms + id + '/';
  const effectiveAlarm = effectiveAlarms + id + '/';
  const settings = resourceSchema('alarm', {
    enabled: { type: 'boolean' }, source: { type: 'string' }, trip_value: { type: 'number' }, clear_value: { type: 'number' },
  });
  const member = profile('alarm', settings);
  const create = api + '/schemas/alarm-collection-create/';
  const fixtureAlarm = { enabled: true, source: 'cabinet-temperature', trip_value: 75, clear_value: 65 };
  const writes = [];
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'), describedby: link(health) } },
    [selected]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' },
      _links: { 'rpt:alarms': link(portAlarms) } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:alarms': link(alarms), 'rpt:devices': link(site + 'devices/') } },
    [alarms]: { _links: { item: [link(siteAlarm)] } },
    [effectiveAlarms]: { meta: { configuration_revision: 'alarms-1' }, _links: { item: [link(effectiveAlarm)] } },
    [effectiveAlarm]: { id, key: 'cabinet-hot', effective: fixtureAlarm, meta: { configuration_revision: 'alarms-1' },
      _links: { self: link(effectiveAlarm), profile: member.relation, 'rpt:source': link(siteAlarm) } },
    [create]: { ...settings, title: 'alarm-collection-create', properties: { ...settings.properties, key: { type: 'string' } },
      required: ['configuration', 'key'] },
    ...member.resources,
    [health]: { servers: [{ url: api }], paths: { '/configuration/ports/{port}/alarms/': { get: {}, post: {
      ...writable, requestBody: { content: { 'application/hal+json': { schema: { $ref: create } } } },
    } } } },
  } });
  await page.route('**' + portAlarms, route => {
    if (route.request().method() === 'POST') {
      writes.push({ change: route.request().postDataJSON(), etag: route.request().headers()['if-match'] });
      return route.fulfill({ status: 201, json: { desired_revision: 'alarms-2' } });
    }
    return route.fulfill({ headers: { ETag: '"alarms-1"' }, json: { meta: { configuration_revision: 'alarms-1' },
      _links: { self: link(portAlarms), 'rpt:effective': link(effectiveAlarms) } } });
  });
  await page.goto('/?view=configuration&task=alarms&port=' + port);
  const panel = page.getByRole('main').locator('.workspace-page');
  await panel.getByRole('button', { name: /Edit .*cabinet-hot/ }).click();
  const dialog = page.getByRole('dialog');
  const trip = dialog.getByRole('spinbutton', { name: 'Trip value' });
  await expect(trip).toHaveValue('75');
  await expect(dialog.getByRole('spinbutton', { name: 'Clear value' })).toHaveValue('65');
  await trip.fill('80');
  await dialog.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => writes).toEqual([{
    etag: '"alarms-1"', change: { key: 'cabinet-hot', configuration: { trip_value: 80 } },
  }]);
});

test('port Interface accepts a new parallel input only on a valid unused pin', async ({ page }) => {
  const href = selected + 'interface/';
  const effective = href.replace('/configuration/', '/effective/');
  const config = { parallel: { device: '/dev/parport0', inputs: { 10: 'ctcss' } } };
  const editor = profile('interface', resourceSchema('interface', { parallel: $defs.interface.properties.parallel }));
  const writes = [];
  const etag = () => '"parallel-' + (writes.length + 1) + '"';
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'), describedby: link(health) } },
    [selected]: { id: port, configuration: { name: '2 m repeater' }, _links: { 'rpt:interface': link(href) } },
    [effective]: { effective: config },
    [health]: { servers: [{ url: api }], paths: { '/configuration/ports/{port}/interface/': { get: {}, patch: writable } } },
    ...editor.resources,
  } });
  await page.route('**' + href, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const patch = request.postDataJSON();
      writes.push({ etag: request.headers()['if-match'], patch });
      for (const { path, value } of patch) config.parallel.inputs[path.split('/').at(-1)] = value;
      return route.fulfill({ status: 202, json: { desired_revision: 'parallel-2' } });
    }
    return route.fulfill({ headers: { ETag: etag() }, json: {
      configuration: config, _links: { self: link(href), profile: editor.relation, 'rpt:effective': link(effective) },
    } });
  });
  await page.goto('/?view=configuration&port=' + port);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'Interface');
  const inputs = panel.getByRole('group', { name: 'Inputs', exact: true });
  const pin = inputs.getByRole('textbox', { name: 'New member key', exact: true });
  const add = inputs.getByRole('button', { name: 'Add named member', exact: true });
  for (const unavailable of ['11', '10']) {
    await pin.fill(unavailable);
    await expect(add).toBeDisabled();
  }
  await pin.fill('12');
  await add.press('Enter');
  await expect(pin).toBeFocused();
  await expect(pin).toHaveValue('');
  await inputs.getByRole('combobox', { name: '12', exact: true }).selectOption({ label: 'cor' });
  await expect(inputs.getByRole('combobox', { name: '10', exact: true }).locator('option:checked')).toHaveText('ctcss');
  await panel.getByRole('button', { name: 'Save', exact: true }).press('Enter');
  await expect.poll(() => writes).toEqual([{ etag: '"parallel-1"', patch: [
    { op: 'add', path: '/configuration/parallel/inputs/12', value: 'cor' },
  ] }]);
});

test('a radio Interface keeps its bindings and routing while shared hardware settings live in Equipment', async ({ page }) => {
  const interfacePath = selected + 'interface/';
  const audioPath = selected + 'tx-audio/';
  const rxPath = selected + 'rx-signaling/';
  const txPath = selected + 'tx-signaling/';
  const device = { type: 'string' };
  const settings = resourceSchema('interface', {
    parallel: { type: 'object', properties: { device, base_address: { type: 'integer' } } },
    serial: { type: 'object', properties: { device, baud_rate: { type: 'integer' } } },
    gpio: { type: 'object', properties: { clip_led_pin: { type: 'integer' } } },
    audio: { type: 'object', properties: { device_identifier: { type: 'string' } } },
  });
  const iface = profile('interface', settings);
  const audio = profile('tx-audio', resourceSchema('tx-audio', {
    output_a_assignment: { type: 'string', enum: ['off', 'voice'] },
    output_b_assignment: { type: 'string', enum: ['off', 'voice'] },
  }));
  const source = { type: 'string', enum: ['dsp', 'parallel', 'external'] };
  const receive = profile('rx-signaling', resourceSchema('rx-signaling', {
    squelch: { type: 'object', properties: { source, level: { type: 'integer' } } },
    ctcss: { type: 'object', properties: { source } },
    dcs: { type: 'object', properties: { source } },
  }));
  const sink = { type: 'object', properties: { source } };
  const transmit = profile('tx-signaling', resourceSchema('tx-signaling', {
    ptt: sink, ctcss: { type: 'object', properties: { source, output: sink } },
    dcs: { type: 'object', properties: { source, output: sink } },
  }));
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), 'rpt:ports': link(api + '/configuration/ports/'), describedby: link(health) } },
    [selected]: { id: port, key: 'two-meters', configuration: { name: '2 m repeater' },
      _links: { 'rpt:interface': link(interfacePath), 'rpt:tx-audio': link(audioPath),
        'rpt:rx-signaling': link(rxPath), 'rpt:tx-signaling': link(txPath) } },
    [site]: { configuration: { name: 'River County Radio' }, _links: { 'rpt:devices': link(site + 'devices/') } },
    ...iface.resources, ...audio.resources, ...receive.resources, ...transmit.resources,
    [health]: { servers: [{ url: api }], paths: Object.fromEntries(['interface', 'tx-audio', 'rx-signaling', 'tx-signaling'].map(key =>
      ['/configuration/ports/{port}/' + key + '/', { get: {}, patch: writable }])) },
  } });
  await page.route('**' + interfacePath, route => route.fulfill({ headers: { ETag: '"i-1"' }, json: {
    configuration: { parallel: { device: '/dev/parport0', base_address: 888 },
      serial: { device: '/dev/ttyUSB0', baud_rate: 9600 }, gpio: { clip_led_pin: 2 },
      audio: { device_identifier: 'hw:2,0' } },
    _links: { self: link(interfacePath), profile: iface.relation },
  } }));
  await page.route('**' + audioPath, route => route.fulfill({ headers: { ETag: '"audio-1"' }, json: {
    configuration: { output_a_assignment: 'voice', output_b_assignment: 'off' },
    _links: { self: link(audioPath), profile: audio.relation },
  } }));
  await page.route('**' + rxPath, route => route.fulfill({ headers: { ETag: '"rx-1"' }, json: {
    configuration: { squelch: { source: 'parallel', level: 50 }, ctcss: { source: 'dsp' }, dcs: { source: 'dsp' } },
    _links: { self: link(rxPath), profile: receive.relation },
  } }));
  await page.route('**' + txPath, route => route.fulfill({ headers: { ETag: '"tx-1"' }, json: {
    configuration: { ptt: { source: 'parallel' },
      ctcss: { source: 'external', output: { source: 'parallel' } },
      dcs: { source: 'external', output: { source: 'parallel' } } },
    _links: { self: link(txPath), profile: transmit.relation },
  } }));
  await page.goto('/?view=configuration&task=interface&port=' + port);
  const main = page.getByRole('main');
  await expect(main.getByRole('textbox', { name: 'Device identifier' })).toHaveValue('hw:2,0');
  const bindings = main.getByRole('textbox', { name: 'Device', exact: true });
  await expect(bindings.nth(0)).toHaveValue('/dev/parport0');
  await expect(bindings.nth(1)).toHaveValue('/dev/ttyUSB0');
  await expect(main.getByRole('combobox', { name: 'Output A assignment' })).toBeVisible();
  await expect(main.getByRole('combobox', { name: 'Output B assignment' })).toBeVisible();
  await expect(main.getByRole('spinbutton', { name: 'Base address' })).toHaveCount(0);
  await expect(main.getByRole('spinbutton', { name: 'Baud rate' })).toHaveCount(0);
  await expect(main.getByRole('spinbutton', { name: 'Clip LED pin' })).toHaveCount(0);
  const receiveBindings = main.getByRole('region', { name: 'Receive bindings', exact: true });
  const transmitBindings = main.getByRole('region', { name: 'Transmit bindings', exact: true });
  await expect(receiveBindings.getByRole('combobox')).toHaveCount(3);
  await expect(transmitBindings.getByRole('combobox')).toHaveCount(5);
  await expect(receiveBindings.getByRole('spinbutton')).toHaveCount(0);
  await page.goto('/?view=configuration&task=rx-signaling&port=' + port);
  await expect(main.getByRole('spinbutton', { name: 'Level', exact: true })).toHaveValue('50');
  await expect(main.getByRole('combobox', { name: /source/i })).toHaveCount(0);
});
