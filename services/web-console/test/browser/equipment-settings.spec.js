import { readFileSync } from 'node:fs';
import { expect, test } from './runner.js';
import { installFixture, openConfigurationTask } from './fixture.js';

const { $defs } = JSON.parse(readFileSync(new URL('../../contracts/repeater-management.schema.json', import.meta.url), 'utf8'));
const api = '/api/v1';
const site = api + '/configuration/site/';
const openapi = api + '/openapi.json';
const changes = api + '/changes/';
const id = 'a978feb9-11b4-4364-9e9a-b39d0ef113d2';
const link = href => ({ href });
const fixtures = [
  {
    task: 'Inputs', profile: 'input', key: 'door-contact',
    configuration: { enabled: true, source: { type: 'gpiod', device: 'gpiochip0', line: 'Door contact' },
      timing: { debounce_ms: 50 } },
    control: 'Debounce (ms)', path: '/configuration/timing/debounce_ms',
    before: 50, next: 125, changed: { timing: { debounce_ms: 125 } },
    async verify(panel) {
      await expect(panel.getByRole('textbox', { name: 'Line', exact: true })).toHaveValue('Door contact');
    },
  },
  {
    task: 'Outputs', profile: 'output', key: 'cabinet-fan-drive',
    configuration: { enabled: true, source: { type: 'hwmon', device: 'fixture-board', channel: 'pwm1' },
      safe_state: 'off', timing: { pulse_ms: 500 } },
    control: 'Pulse (ms)', path: '/configuration/timing/pulse_ms',
    before: 500, next: 750, changed: { timing: { pulse_ms: 750 } },
    async verify(panel) {
      await expect(panel.getByRole('textbox', { name: 'Channel', exact: true })).toHaveValue('pwm1');
    },
  },
  {
    task: 'Alarms', profile: 'alarm', key: 'cabinet-overheat',
    configuration: { enabled: true, source: 'temperature', condition: 'above', trip_value: 37, clear_value: 34, latched: false },
    control: 'Latched', path: '/configuration/latched',
    before: false, next: true, changed: { latched: true },
    async verify(panel) {
      const condition = panel.getByRole('combobox', { name: 'Condition', exact: true });
      await expect(condition.locator('option:checked')).toHaveText('Above');
    },
  },
];

for (const fixture of fixtures) {
  test('Equipment saves typed ' + fixture.profile + ' settings through the advertised member', async ({ page }) => {
    const relation = fixture.task.toLowerCase();
    const collection = site + relation + '/';
    const member = collection + id + '/';
    const effective = member.replace('/configuration/', '/effective/');
    const profile = api + '/profiles/' + fixture.profile + '/';
    const schema = api + '/schemas/' + fixture.profile + '/';
    const calls = [];
    let revision = 1;
    let configuration = fixture.configuration;
    await installFixture(page, { resources: {
      [api + '/']: { _links: { 'rpt:site': link(site), describedby: link(openapi) } },
      [site]: { configuration: { name: 'Fixture station' }, _links: { ['rpt:' + relation]: link(collection) } },
      [collection]: { configuration: { members: [id] }, _links: { self: link(collection), item: [link(member)] } },
      [profile]: { profile: fixture.profile, _links: { describedby: link(schema) } },
      [schema]: { type: 'object', title: fixture.profile, properties: { configuration: $defs[fixture.profile] },
        $defs, required: ['configuration'], additionalProperties: false },
      [openapi]: { servers: [{ url: api }], paths: { ['/configuration/site/' + relation + '/{member}/']: {
        get: {}, patch: {
          parameters: [{ in: 'header', name: 'If-Match', required: true }],
          requestBody: { content: { 'application/json-patch+json': { schema: { type: 'array' } } } },
        },
      } } },
    } });
    await page.route('**' + effective, route => route.fulfill({ json: {
      effective: configuration, meta: { configuration_revision: 'fixture-' + revision },
    } }));
    await page.route('**' + changes, route => route.fulfill({ json: { status: {
      desired_revision: 'fixture-' + revision, active_revision: 'fixture-' + revision, storage: 'ready',
    } } }));
    await page.route('**' + member, route => {
      const request = route.request();
      const validator = '"equipment-' + revision + '"';
      if (request.method() === 'GET') return route.fulfill({ headers: { ETag: validator }, json: {
        id, key: fixture.key, configuration, meta: { configuration_revision: 'fixture-' + revision },
        _links: { self: link(member), profile: link(profile), 'rpt:effective': link(effective) },
      } });
      if (request.method() !== 'PATCH') return route.fulfill({ status: 405 });
      calls.push({ etag: request.headers()['if-match'], body: request.postDataJSON() });
      if (calls.at(-1).etag !== validator) return route.fulfill({ status: 412 });
      configuration = { ...configuration, ...fixture.changed };
      revision++;
      return route.fulfill({ status: 202, json: {
        desired_revision: 'fixture-' + revision, _links: { self: link(member), 'rpt:changes': link(changes) },
      } });
    });

    await page.goto('/?view=configuration');
    const list = await openConfigurationTask(page, 'Equipment', fixture.task);
    await list.getByRole('button', { name: new RegExp('^Edit.*' + fixture.key) }).press('Enter');
    const panel = page.getByRole('dialog', { name: fixture.key, exact: true });
    await expect(panel).toBeVisible();
    await fixture.verify(panel);
    const checkbox = typeof fixture.before === 'boolean';
    const control = panel.getByRole(checkbox ? 'checkbox' : 'spinbutton', { name: fixture.control, exact: true });
    if (checkbox) {
      await expect(control).not.toBeChecked();
      await control.check();
    } else {
      await expect(control).toHaveValue(String(fixture.before));
      await control.fill(String(fixture.next));
    }
    expect(calls).toHaveLength(0);
    const save = panel.getByRole('button', { name: 'Save', exact: true });
    await save.press('Enter');
    await expect.poll(() => calls).toEqual([{ etag: '"equipment-1"',
      body: [{ op: 'replace', path: fixture.path, value: fixture.next }] }]);
    await expect(save).toBeDisabled();
    if (checkbox) await expect(control).toBeChecked();
    else await expect(control).toHaveValue(String(fixture.next));
    await expect(panel).not.toContainText(id);
  });
}
