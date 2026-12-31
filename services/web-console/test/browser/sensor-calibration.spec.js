import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));

test('enabling two-point sensor calibration requires all four endpoints before review', async ({ page }) => {
  const api = '/api/v1';
  const site = api + '/configuration/site/';
  const collection = site + 'sensors/';
  const id = 'a978feb9-11b4-4364-9e9a-b39d0ef113d2';
  const member = collection + id + '/';
  const effective = member.replace('/configuration/', '/effective/');
  const profile = api + '/profiles/sensor/';
  const schema = api + '/schemas/sensor/';
  const openapi = api + '/openapi.json';
  const link = href => ({ href });
  const configuration = { enabled: true, source: { type: 'hwmon', device: 'board', channel: 'temp1' } };
  const calls = [];
  await installFixture(page, { resources: {
    [api + '/']: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
    [site]: { configuration: { name: 'Fixture station' }, _links: { 'rpt:sensors': link(collection) } },
    [collection]: { configuration: { members: [id] }, _links: { item: [link(member)] } },
    [profile]: { profile: 'sensor', _links: { describedby: link(schema) } },
    [schema]: { type: 'object', properties: { configuration: $defs.sensor },
      $defs: { sensorSource: $defs.sensorSource, nodeName: $defs.nodeName, messageTemplate: $defs.messageTemplate } },
    [effective]: { effective: { ...configuration, calibration: { mode: 'none' } } },
    [openapi]: { servers: [{ url: api }], paths: { '/configuration/site/sensors/{member}/': { get: {}, patch: {
      parameters: [{ in: 'header', name: 'If-Match', required: true }],
      requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
    } } } },
  } });
  await page.route('**' + member, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      calls.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      return route.fulfill({ status: 202, json: { desired_revision: 'sensor-next' } });
    }
    return route.fulfill({ headers: { ETag: '"sensor-draft"' }, json: {
      id, key: 'cabinet-temperature', configuration,
      _links: { self: link(member), profile: link(profile), 'rpt:effective': link(effective) },
    } });
  });

  await page.goto('/?view=configuration');
  const list = await openConfigurationTask(page, 'Equipment', 'Sensors');
  await list.getByRole('button', { name: /^Edit.*cabinet-temperature/ }).press('Enter');
  const panel = page.getByRole('dialog', { name: 'cabinet-temperature', exact: true });
  const calibration = panel.getByRole('group', { name: 'Calibration', exact: true });
  const input = calibration.getByRole('group', { name: 'Input', exact: true });
  const value = calibration.getByRole('group', { name: 'Value', exact: true });
  const low = group => group.getByRole('spinbutton', { name: 'Low', exact: true });
  const high = group => group.getByRole('spinbutton', { name: 'High', exact: true });
  const save = panel.getByRole('button', { name: 'Save', exact: true });
  await expect(low(input)).toHaveJSProperty('required', false);
  await calibration.getByRole('combobox', { name: 'Operating mode', exact: true }).selectOption({ label: 'Two point' });
  await save.click();
  const alert = panel.getByRole('alert');
  await expect(alert.getByRole('button')).toHaveCount(4);
  await alert.getByRole('button', { name: 'Low', exact: true }).first().click();
  await expect(low(input)).toBeFocused();
  await expect(low(input)).toHaveAccessibleDescription('Provide a value for this field.');
  expect(calls).toHaveLength(0);

  await low(input).fill('0');
  await high(input).fill('2.5');
  await low(value).fill('-10');
  await high(value).fill('30');
  expect(calls).toHaveLength(0);
  await panel.getByRole('button', { name: 'Save', exact: true }).click();
  await expect.poll(() => calls).toEqual([{ etag: '"sensor-draft"', body: [
    { op: 'add', path: '/configuration/calibration',
      value: { mode: 'two_point', input: { low: 0, high: 2.5 }, value: { low: -10, high: 30 } } },
  ] }]);
});
