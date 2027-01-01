import { expect, test } from './runner.js';
import { homeHeading, installFixture, openConfigurationTask, openNavigationPage, port } from './fixture.js';

const mount = '/api/v1';
const sitePath = mount + '/configuration/site/';
const portsPath = mount + '/configuration/ports/';
const portPath = portsPath + port + '/';
const siteAudio = sitePath + 'rx/audio/';
const portAudio = portPath + 'rx/audio/';
const siteTxAudio = sitePath + 'tx/audio/';
const portTxAudio = portPath + 'tx/audio/';
const effective = path => path.replace('/configuration/', '/effective/');
const profile = mount + '/profiles/rx-audio/';
const schema = mount + '/schemas/rx-audio/';
const txProfile = mount + '/profiles/tx-audio/';
const txSchema = mount + '/schemas/tx-audio/';
const changes = mount + '/changes/';
const link = href => ({ href });
const audio = {
  'rpt:rx-audio': link('rx/audio/'), 'rpt:tx-audio': link('tx/audio/'),
  'rpt:sections': [link('rx/audio/'), link('tx/audio/')],
};
const tag = revision => '"settings-' + revision + '"';

async function installAudio(page, {
  concurrentChange, siteAvailable = () => true, changeSiteOnReadback = false, waitForReadback, multiport, conflictValidator,
} = {}) {
  const calls = [];
  let revision = 1;
  const local = { input_gain_db: 4, output_gain_db: 2 };
  const site = { enabled: false, input_gain_db: -4.25, output_gain_db: 0 };
  const current = body => ({ ...body, meta: { configuration_revision: 'settings-' + revision } });
  const section = (path, configuration, profileUrl = profile) => current({ configuration, _links: {
    self: link(path), profile: link(profileUrl), 'rpt:effective': link(effective(path)),
  } });
  const gain = { type: 'number', minimum: -30, maximum: 30 };
  const tx = { output_gain_db: 0 };
  const patch = { get: {}, patch: {
    parameters: [{ in: 'header', name: 'If-Match', required: true }],
    requestBody: { content: { 'application/json-patch+json': {} } },
  } };
  const responses = {
    [mount + '/']: () => ({ _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), describedby: link('openapi.json') } }),
    [mount + '/openapi.json']: () => ({ servers: [{ url: mount }], paths: {
      '/configuration/ports/{port}/rx/audio/': patch,
      '/configuration/ports/{port}/tx/audio/': patch,
    } }),
    [sitePath]: () => current({ configuration: { name: 'Site', multiport }, _links: { self: link(sitePath), ...audio } }),
    [portsPath]: () => current({ _links: { item: [link(portPath)] } }),
    [portPath]: () => current({ id: port, configuration: { name: 'Radio port' }, _links: { self: link(portPath), ...audio } }),
    [siteAudio]: () => section(siteAudio, site),
    [portAudio]: () => section(portAudio, local),
    [effective(siteAudio)]: () => {
      // A separate author saves after the port and site resource reads for the accepted Reset.
      if (changeSiteOnReadback && revision === 2) {
        site.input_gain_db = -6.5;
        revision++;
      }
      return current({ effective: site });
    },
    [effective(portAudio)]: () => current({ effective: { ...site, ...local } }),
    [siteTxAudio]: () => section(siteTxAudio, tx, txProfile),
    [portTxAudio]: () => section(portTxAudio, {}, txProfile),
    [effective(siteTxAudio)]: () => current({ effective: tx }),
    [effective(portTxAudio)]: () => current({ effective: tx }),
    [txProfile]: () => ({ profile: 'tx-audio', _links: { describedby: link(txSchema) } }),
    [txSchema]: () => ({ title: 'tx-audio', type: 'object', required: ['configuration'],
      properties: { configuration: { type: 'object', properties: { output_gain_db: gain } } },
    }),
    [profile]: () => ({ profile: 'rx-audio', _links: { describedby: link(schema) } }),
    [schema]: () => ({ title: 'rx-audio', type: 'object', required: ['configuration'],
      properties: { configuration: { type: 'object', properties: {
        enabled: { type: 'boolean' }, input_gain_db: gain, output_gain_db: gain,
      } } },
    }),
    [changes]: () => ({ status: { active_revision: 'settings-' + revision,
      desired_revision: 'settings-' + revision, storage: 'ready', historical_activation: 'confirmed',
    } }),
  };
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (request.method() === 'GET') {
      if (path === effective(siteAudio) && !siteAvailable()) {
        return route.fulfill({ status: 503, json: { error: 'unavailable' } });
      }
      if (path === portAudio) await waitForReadback?.(revision);
      const body = responses[path]?.();
      const etag = path === portAudio && revision > 1 && conflictValidator ? conflictValidator(revision) : tag(revision);
      return route.fulfill({ status: body ? 200 : 404, headers: etag ? { ETag: etag } : {}, json: body ?? {} });
    }
    if (request.method() !== 'PATCH' || path !== portAudio) return route.fulfill({ status: 405, json: {} });
    const etag = request.headers()['if-match'];
    const body = request.postDataJSON();
    calls.push({ etag, body });
    if (conflictValidator && revision === 1) revision++;
    if (concurrentChange && revision === 1) {
      if (concurrentChange === 'remove-port-gain') delete local.input_gain_db;
      else site.input_gain_db = -6.5;
      revision++;
    }
    if (etag !== tag(revision)) {
      return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    }
    for (const change of body) {
      const key = change.path.split('/').at(-1);
      if (change.op === 'remove') delete local[key];
      else local[key] = change.value;
    }
    revision++;
    return route.fulfill({ status: 202, json: { desired_revision: 'settings-' + revision,
      _links: { self: link(portAudio), 'rpt:changes': link(changes) },
    } });
  });
  return calls;
}

async function openAudio(page) {
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
}

async function saveSettings(page) {
  await page.getByRole('button', { name: 'Save', exact: true }).click();
}

test('receive signaling saves RF DTMF gain without sending it to hardware preview', async ({ page }) => {
  const signaling = portPath + 'rx/signaling/';
  const preview = signaling + 'preview/';
  const profilePath = mount + '/profiles/rx-signaling/';
  const schemaPath = mount + '/schemas/rx-signaling/';
  const calls = [];
  const previews = [];
  let gain = 0;
  let level = 200;
  await installFixture(page, { resources: {
    [mount + '/']: { _links: { 'rpt:site': link(sitePath), 'rpt:ports': link(portsPath), describedby: link('openapi.json') } },
    [mount + '/openapi.json']: { servers: [{ url: mount }], paths: {
      [signaling.slice(mount.length)]: { get: {}, patch: {
        requestBody: { content: { 'application/json-patch+json': {} } },
      } },
      [preview.slice(mount.length) + '{preview}/']: { put: {
        parameters: [{ in: 'header', name: 'If-Match' }, { in: 'header', name: 'If-None-Match' }],
        requestBody: { content: { 'application/hal+json': {} } },
      }, delete: { parameters: [{ in: 'header', name: 'If-Match', required: true }] } },
    } },
    [sitePath]: { configuration: { name: 'Site' }, _links: { self: link(sitePath) } },
    [portsPath]: { _links: { item: [link(portPath)] } },
    [portPath]: { id: port, configuration: { name: 'Radio port' }, _links: {
      self: link(portPath), 'rpt:rx-signaling': link(signaling), 'rpt:sections': [link(signaling)],
    } },
    [profilePath]: { profile: 'rx-signaling', _links: { describedby: link(schemaPath) } },
    [schemaPath]: { type: 'object', properties: { configuration: { type: 'object', properties: {
      dtmf: { type: 'object', properties: { gain_db: { type: 'number', minimum: -30, maximum: 30 } } },
      squelch: { type: 'object', properties: { level: { type: 'integer', minimum: 0, maximum: 999 } } },
    } } } },
  } });
  await page.route('**' + signaling, route => {
    const request = route.request();
    if (request.method() === 'PATCH') {
      const body = request.postDataJSON();
      calls.push({ etag: request.headers()['if-match'], body });
      gain = body.find(change => change.path === '/configuration/dtmf/gain_db')?.value ?? gain;
      level = body.find(change => change.path === '/configuration/squelch/level')?.value ?? level;
      return route.fulfill({ status: 202, json: { desired_revision: 'dtmf-2' } });
    }
    return route.fulfill({ headers: { ETag: '"dtmf-1"' }, json: {
      configuration: { dtmf: { gain_db: gain }, squelch: { level } },
      _links: { self: link(signaling), profile: link(profilePath), 'rpt:preview': link(preview) },
    } });
  });
  await page.route('**' + preview + '**', route => {
    if (route.request().method() === 'DELETE') return route.fulfill({ status: 204 });
    previews.push(route.request().postDataJSON());
    return route.fulfill({ headers: { ETag: '"preview-1"' }, json: { phase: 'applied', lease_seconds: 60 } });
  });
  await page.goto('/?view=configuration&port=' + port);
  await openConfigurationTask(page, 'Radio & Audio', 'RX signaling');
  const input = page.getByRole('spinbutton', { name: 'DTMF decoder input gain (dB)', exact: true });
  await expect(input).toHaveValue('0');
  await input.fill('4.5');
  await page.getByRole('spinbutton', { name: /level/i }).fill('250');
  await expect.poll(() => previews.at(-1)).toEqual({
    base_etag: '"dtmf-1"', configuration: { dtmf: { gain_db: 0 }, squelch: { level: 250 } },
  });
  await saveSettings(page);
  await expect.poll(() => calls).toEqual([{ etag: '"dtmf-1"', body: [
    { op: 'replace', path: '/configuration/dtmf/gain_db', value: 4.5 },
    { op: 'replace', path: '/configuration/squelch/level', value: 250 },
  ] }]);
});

test('port controls edit inherited values directly and Reset stages sparse removals', async ({ page }) => {
  const calls = await installAudio(page);
  await openAudio(page);
  const enabled = page.getByRole('checkbox', { name: 'Enable receive audio' });
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await expect(enabled).toBeEnabled();
  await expect(enabled).not.toBeChecked();
  await expect(gain).toHaveValue('4');
  await expect(page.getByRole('button', { name: /Override/ })).toHaveCount(0);
  await enabled.check();
  await gain.fill('-31');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(gain).toHaveAccessibleDescription('Enter a number within the allowed range.');
  await gain.fill('-4.25');

  const output = page.getByRole('spinbutton', { name: 'Receive output gain (dB)', exact: true });
  const slider = page.getByRole('slider', { name: /^Adjust .*Receive output gain \(dB\)/ });
  await expect(slider).toHaveValue('2');
  await expect(output).toHaveValue('2');
  await slider.press('ArrowUp');
  const adjusted = await slider.inputValue();
  expect(Number(adjusted)).toBeGreaterThan(2);
  expect(Number(adjusted)).toBeLessThan(30);
  await expect(output).toHaveValue(adjusted);
  await slider.press('Tab');
  await expect(output).toBeFocused();
  expect(calls).toHaveLength(0);

  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.getByText(/Active revision.*settings-2/)).toBeVisible();
  expect(calls).toEqual([{ etag: tag(1), body: [
    { op: 'add', path: '/configuration/enabled', value: true },
    { op: 'remove', path: '/configuration/input_gain_db' },
    { op: 'replace', path: '/configuration/output_gain_db', value: Number(adjusted) },
  ] }]);

  await page.getByRole('button', { name: 'Reset to Defaults', exact: true }).click();
  await expect(enabled).not.toBeChecked();
  await expect(gain).toHaveValue('-4.25');
  expect(calls).toHaveLength(1);
  await saveSettings(page);
  await expect(page.getByText(/Active revision.*settings-3/)).toBeVisible();
  expect(calls[1]).toEqual({ etag: tag(2), body: [
    { op: 'remove', path: '/configuration/enabled' },
    { op: 'remove', path: '/configuration/output_gain_db' },
  ] });
});

test('keyboard Save restores Settings focus unless the operator moved focus during readback', async ({ page }) => {
  const readback = Promise.withResolvers();
  const calls = await installAudio(page, { waitForReadback: revision => revision === 3 ? readback.promise : undefined });
  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const settings = page.getByRole('group', { name: 'Settings', exact: true });
  await gain.fill('7');
  await save.press('Enter');
  await expect(page.getByText(/Active revision.*settings-2/)).toBeVisible();
  await expect(settings).toBeFocused();
  await expect(gain).toHaveValue('7');
  await expect(save).toBeDisabled();

  const back = page.getByRole('main').getByRole('button', { name: 'Back', exact: true });
  await gain.fill('8');
  await save.press('Enter');
  try {
    await expect(page.getByText(/Active revision.*settings-3/)).toBeVisible();
    await expect(gain).toBeDisabled();
    await back.focus();
    await expect(back).toBeFocused();
  } finally {
    readback.resolve();
  }
  await expect(gain).toBeEnabled();
  await expect(gain).toHaveValue('8');
  await expect(back).toBeFocused();
  expect(calls).toEqual([
    { etag: tag(1), body: [{ op: 'replace', path: '/configuration/input_gain_db', value: 7 }] },
    { etag: tag(2), body: [{ op: 'replace', path: '/configuration/input_gain_db', value: 8 }] },
  ]);
});

test('an unavailable site default blocks a port save until the typed edit can be compared again', async ({ page }) => {
  let available = false;
  let refreshes = 0;
  const readback = Promise.withResolvers();
  const calls = await installAudio(page, {
    siteAvailable: () => available,
    waitForReadback: () => {
      if (available) {
        refreshes++;
        return readback.promise;
      }
    },
  });
  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(page.getByText(
    'Site defaults could not be read at the same configuration revision. Read the current settings before saving.',
  )).toBeVisible();
  await gain.fill('-4.25');
  await expect(save).toBeDisabled();
  expect(calls).toHaveLength(0);

  available = true;
  const refresh = page.getByRole('button', { name: 'Read current settings', exact: true });
  await refresh.press('Enter');
  try {
    await expect.poll(() => refreshes).toBe(1);
    await expect(refresh).toHaveAttribute('aria-disabled', 'true');
    await refresh.press('Enter');
    expect(refreshes).toBe(1);
  } finally {
    readback.resolve();
  }
  const compare = page.getByRole('button', { name: 'Review draft against current values', exact: true });
  await expect(compare).toBeEnabled();
  await compare.press('Enter');
  await expect(page.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(gain).toHaveValue('-4.25');
  expect(refreshes).toBe(1);
  expect(calls).toHaveLength(0);
  await saveSettings(page);
  await expect(page.getByText(/Active revision.*settings-2/)).toBeVisible();
  expect(calls).toEqual([{ etag: tag(1), body: [{ op: 'remove', path: '/configuration/input_gain_db' }] }]);
});

test('a stale site value is compared again against the preserved typed edit', async ({ page }) => {
  const calls = await installAudio(page, { concurrentChange: 'change-site-gain' });
  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  await gain.fill('-4.25');
  await saveSettings(page);
  await expect(page.getByRole('heading', { name: 'Current site defaults' })).toBeVisible();
  await page.getByRole('button', { name: 'Review draft against current values' }).click();
  await expect(gain).toHaveValue('-4.25');
  expect(calls).toHaveLength(1);
  await saveSettings(page);
  await expect(page.getByText(/Active revision.*settings-3/)).toBeVisible();
  expect(calls).toEqual([
    { etag: tag(1), body: [{ op: 'remove', path: '/configuration/input_gain_db' }] },
    { etag: tag(2), body: [{ op: 'replace', path: '/configuration/input_gain_db', value: -4.25 }] },
  ]);
});

test('switching settings scope aborts a pending stale-draft comparison', async ({ page }) => {
  const read = Promise.withResolvers();
  const release = Promise.withResolvers();
  let hold = false;
  const calls = await installAudio(page, { siteAvailable: () => false, waitForReadback: () => {
    if (!hold) return;
    read.resolve();
    return release.promise;
  } });
  await openAudio(page);
  const refresh = page.getByRole('button', { name: 'Read current settings', exact: true });
  await expect(refresh).toBeVisible();
  hold = true;
  try {
    await refresh.click();
    await read.promise;
    const aborted = page.waitForEvent('requestfailed', request => new URL(request.url()).pathname === portAudio);
    await page.evaluate(() => {
      history.pushState(null, '', '?view=configuration');
      window.dispatchEvent(new PopStateEvent('popstate'));
    });
    expect((await aborted).failure()).toBeTruthy();
  } finally {
    hold = false;
    release.resolve();
  }
  expect(calls).toEqual([]);
  await expect(page.getByRole('button', { name: 'Review draft against current values' })).toHaveCount(0);
});

for (const [name, validator] of [['unchanged', () => tag(1)], ['weak', revision => 'W/' + tag(revision)], ['absent', () => null]]) {
  test(`ordinary settings retain edits and avoid a replay after a ${name} readback validator`, async ({ page }) => {
    const calls = await installAudio(page, { conflictValidator: validator });
    await openAudio(page);
    const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
    await gain.fill('3.5');
    await saveSettings(page);
    await expect(page.getByRole('alert')).toContainText('The configuration changed');
    await expect(page.getByRole('button', { name: 'Review draft against current values', exact: true })).toBeVisible();
    await expect(gain).toHaveValue('3.5');
    expect(calls).toEqual([{ etag: tag(1), body: [{ op: 'replace', path: '/configuration/input_gain_db', value: 3.5 }] }]);
  });
}

test('reviewing a concurrent removal of a port gain preserves the draft for one new Save', async ({ page }) => {
  const calls = await installAudio(page, { concurrentChange: 'remove-port-gain' });
  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  await expect(gain).toHaveValue('4');
  await gain.fill('3');
  await save.press('Enter');

  await expect(page.getByRole('heading', { name: 'Changes on the controller since this draft was opened' })).toBeVisible();
  await expect(page.getByRole('term').filter({ hasText: '/configuration/input_gain_db' })).toBeVisible();
  await expect(page.getByRole('definition').filter({ hasText: /^Removed$/ })).toBeVisible();
  await expect(save).toBeDisabled();
  await page.getByRole('button', { name: 'Review draft against current values', exact: true }).press('Enter');
  await expect(page.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(gain).toHaveValue('3');
  const path = '/configuration/input_gain_db';
  const rejected = { etag: tag(1), body: [{ op: 'replace', path, value: 3 }] };
  expect(calls).toEqual([rejected]);
  await save.press('Enter');
  await expect(page.getByText(/Active revision.*settings-3/)).toBeVisible();
  await expect(gain).toHaveValue('3');
  expect(calls).toEqual([rejected, { etag: tag(2), body: [{ op: 'add', path, value: 3 }] }]);
});

test('an accepted port Reset waits for matching readback without replaying the write', async ({ page }) => {
  const readback = Promise.withResolvers();
  let readAttempts = 0;
  const calls = await installAudio(page, {
    changeSiteOnReadback: true,
    waitForReadback: revision => {
      if (revision === 3) {
        readAttempts++;
        return readback.promise;
      }
    },
  });
  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const reset = page.getByRole('button', { name: 'Reset to Defaults', exact: true });
  const save = page.getByRole('button', { name: 'Save', exact: true });
  const readSaved = page.getByRole('button', { name: 'Read saved settings', exact: true });
  const removals = [
    { op: 'remove', path: '/configuration/input_gain_db' },
    { op: 'remove', path: '/configuration/output_gain_db' },
  ];

  await expect(gain).toHaveValue('4');
  await reset.press('Enter');
  await expect(gain).toHaveValue('-4.25');
  expect(calls).toHaveLength(0);
  await saveSettings(page);

  await expect(page.getByText('The saved settings could not be read. Refresh them before making another change.')).toBeVisible();
  await expect(gain).toHaveValue('-4.25');
  await expect(gain).toBeDisabled();
  await expect(save).toBeDisabled();
  await expect(reset).toBeDisabled();
  expect(calls).toEqual([{ etag: tag(1), body: removals }]);

  await readSaved.press('Enter');
  try {
    await expect.poll(() => readAttempts).toBe(1);
    await expect(readSaved).toHaveAttribute('aria-disabled', 'true');
    await readSaved.press('Enter');
    expect(readAttempts).toBe(1);
  } finally {
    readback.resolve();
  }
  await expect(page.getByRole('group', { name: 'Settings', exact: true })).toBeFocused();
  await expect(gain).toBeEnabled();
  await expect(gain).toHaveValue('-6.5');
  await expect(readSaved).toHaveCount(0);
  await expect(save).toBeDisabled();
  expect(readAttempts).toBe(1);
  expect(calls).toEqual([{ etag: tag(1), body: removals }]);

  await gain.fill('3.75');
  await saveSettings(page);
  await expect(page.getByText(/Active revision.*settings-4/)).toBeVisible();
  expect(calls[1]).toEqual({ etag: tag(3), body: [
    { op: 'add', path: '/configuration/input_gain_db', value: 3.75 },
  ] });
});

for (const readbackKind of ['accepted', 'stale', 'manual']) {
  test(`switching settings scope cancels the ${readbackKind} save readback`, async ({ page }) => {
    const accepted = readbackKind !== 'stale';
    const manual = readbackKind === 'manual';
    const calls = await installAudio(page, { multiport: true, concurrentChange: accepted ? undefined : 'remove-port-gain',
      changeSiteOnReadback: manual });
    await openAudio(page);
    const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
    await expect(gain).toHaveValue('4');
    await gain.fill('8');
    const readSaved = page.getByRole('button', { name: 'Read saved settings', exact: true });
    if (manual) {
      await saveSettings(page);
      await expect(readSaved).toBeVisible();
    }
    const requested = Promise.withResolvers();
    const release = Promise.withResolvers();
    const readback = '**' + (accepted ? portAudio : effective(siteAudio));
    await page.route(readback, async route => {
      if (route.request().method() !== 'GET') return route.fallback();
      requested.resolve(route.request());
      await release.promise;
      return route.fallback();
    });

    try {
      if (manual) await readSaved.press('Enter');
      else await saveSettings(page);
      const request = await requested.promise;
      const canceled = page.waitForEvent('requestfailed', candidate => candidate === request);
      await openNavigationPage(page, 'Home');
      await openNavigationPage(page, 'Controller Settings', 'Application Settings');
      await canceled;
    } finally {
      release.resolve();
    }

    await expect(page.getByRole('alert')).toHaveCount(0);
    await openAudio(page);
    await expect(gain).toHaveValue(accepted ? '8' : '-4.25');
    expect(calls).toEqual([{ etag: tag(1), body: [
      { op: 'replace', path: '/configuration/input_gain_db', value: 8 },
    ] }]);
  });
}

test('correcting one invalid audio gain leaves the other validation error available', async ({ page }) => {
  const calls = await installAudio(page);
  await openAudio(page);
  const input = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const output = page.getByRole('spinbutton', { name: 'Receive output gain (dB)', exact: true });
  await page.getByRole('checkbox', { name: 'Enable receive audio' }).check();
  await input.fill('-31');
  await output.fill('31');
  await saveSettings(page);

  const alerts = page.getByRole('alert');
  const inputError = alerts.getByRole('button', { name: 'Receive input gain (dB)', exact: true });
  const outputError = alerts.getByRole('button', { name: 'Receive output gain (dB)', exact: true });
  await expect(inputError).toBeVisible();
  await expect(outputError).toBeVisible();
  await input.fill('-5');
  await expect(inputError).toHaveCount(0);
  await expect(outputError).toBeVisible();
  await outputError.press('Enter');
  await expect(output).toBeFocused();
  expect(calls).toHaveLength(0);

  await output.fill('3');
  await expect(outputError).toHaveCount(0);
  await saveSettings(page);
  await expect.poll(() => calls).toEqual([{ etag: tag(1), body: [
    { op: 'add', path: '/configuration/enabled', value: true },
    { op: 'replace', path: '/configuration/input_gain_db', value: -5 },
    { op: 'replace', path: '/configuration/output_gain_db', value: 3 },
  ] }]);
});

test('Reset survives a stale validator and leaves another settings draft intact', async ({ page }) => {
  const calls = await installAudio(page, { concurrentChange: 'change-site-gain' });
  await openAudio(page);
  const panel = await openConfigurationTask(page, 'Radio & Audio', 'TX audio');
  const transmitGain = panel.getByRole('spinbutton', { name: 'Output gain (dB)', exact: true });
  await expect(transmitGain).toHaveValue('0');
  await transmitGain.fill('8');

  await openConfigurationTask(page, 'Radio & Audio', 'RX audio');
  const receiveGain = panel.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const reset = panel.getByRole('button', { name: 'Reset to Defaults', exact: true });
  await expect(reset).toHaveCount(1);
  await reset.click();
  await expect(receiveGain).toHaveValue('-4.25');
  await expect(panel.getByText('Save to apply these defaults.', { exact: false })).toBeVisible();
  await expect(panel.getByRole('status')).toHaveCount(0);
  expect(calls).toHaveLength(0);
  await saveSettings(page);

  await expect(panel.getByRole('heading', { name: 'Current site defaults' })).toBeVisible();
  await panel.getByRole('button', { name: 'Review draft against current values' }).click();
  await expect(receiveGain).toHaveValue('-6.5');
  await expect(panel.getByRole('button', { name: 'Save', exact: true })).toBeEnabled();
  expect(calls).toHaveLength(1);
  await saveSettings(page);
  await expect(panel.getByText(/Active revision.*settings-3/)).toBeVisible();
  const removals = [
    { op: 'remove', path: '/configuration/input_gain_db' },
    { op: 'remove', path: '/configuration/output_gain_db' },
  ];
  expect(calls).toEqual([{ etag: tag(1), body: removals }, { etag: tag(2), body: removals }]);

  await openConfigurationTask(page, 'Radio & Audio', 'TX audio');
  await expect(transmitGain).toHaveValue('8');
});

test('a successful port save keeps the new runtime owner when an older roster check fails', async ({ page }) => {
  const calls = await installAudio(page);
  const status = mount + '/status/ports/' + port + '/';
  const snapshotPath = mount + '/status/snapshot/';
  const streamPath = mount + '/status/stream/';
  let cut;
  let stream;
  let checking = false;
  let generation = '1';
  let rosterReads = 0;
  const requested = Promise.withResolvers();
  const release = Promise.withResolvers();
  await page.route('**' + portsPath, async route => {
    if (!checking) return route.fallback();
    rosterReads++;
    requested.resolve(route.request());
    await release.promise;
    return route.fulfill({ status: 503, json: { error: 'unavailable' } });
  });
  await page.route('**' + portPath, route => route.fulfill({ json: {
    id: port, configuration: { name: 'Radio port' }, _links: { ...audio, 'rpt:status': link(status) },
  } }));
  await page.route('**' + status, route => route.fulfill({ json: {
    _links: { 'rpt:status-snapshot': link(snapshotPath), 'rpt:status-stream': link(streamPath) },
  } }));
  await page.route('**' + snapshotPath + '**', route => {
    const params = new URL(route.request().url()).searchParams;
    cut = {
      snapshot_id: 'activation-' + generation, boot_id: 'test-boot', state_cursor: generation === '1' ? '1' : '4', monotonic_ms: '100',
      observed_at: null, page_index: 0, complete: true, active_revision: 'settings-' + generation,
      selection: { site: false, ports: [port], topics: params.get('topics').split(',') },
      status: { ports: { [port]: {
        identity: { id: port, key: 'radio-port', generation, state: 'active' },
        radio_signals: { physical_transmit: { quality: 'valid', physical_ptt: generation === '1' } },
      } } },
    };
    return route.fulfill({ json: cut });
  });
  await page.routeWebSocket('**' + streamPath + '**', socket => {
    stream = socket;
    stream.send(JSON.stringify({ boot_id: cut.boot_id, type: 'snapshot', seq: '1', data: cut }));
  });

  await openAudio(page);
  const gain = page.getByRole('spinbutton', { name: 'Receive input gain (dB)', exact: true });
  const ptt = page.getByRole('table', { name: 'Transmit indicators', exact: true }).getByRole('row')
    .filter({ has: page.getByRole('rowheader', { name: 'PTT', exact: true }) }).getByRole('cell');
  await expect.poll(() => Boolean(stream)).toBe(true);
  await expect(ptt).toHaveText('On');
  await gain.fill('3.75');
  await saveSettings(page);
  await expect(page.getByText(/Active revision.*settings-2/)).toBeVisible();
  expect(calls).toHaveLength(1);

  function event(seq, kind, operation, subject, data) {
    stream.send(JSON.stringify({
      type: 'event', boot_id: cut.boot_id, seq, state_cursor: seq, monotonic_ms: String(100 + Number(seq)),
      scope: { port_id: port }, kind, operation, subject, data,
    }));
  }

  checking = true;
  try {
    event('2', 'port.removed', 'remove', { type: 'port', id: port, generation: '1' }, {});
    const staleRequest = await requested.promise;
    const settled = Promise.race([
      page.waitForEvent("requestfailed", request => request === staleRequest),
      page.waitForEvent("requestfinished", request => request === staleRequest),
    ]);
    await expect(ptt).toHaveText('Unavailable');
    expect(new URL(page.url()).searchParams.get('port')).toBe(port);
    generation = '2';
    event('3', 'port.added', 'upsert', { type: 'port', id: port, generation: '2' },
      { id: port, key: 'radio-port', generation: '2', state: 'active' });
    event('4', 'transmit.physical_changed', 'upsert', { type: 'radio', id: 'physical_transmit', generation: '2' },
      { quality: 'valid', physical_ptt: false });
    await expect(ptt).toHaveText('Off');
    release.resolve();
    await settled;
    // Give the completed fetch and React render a turn before checking the live cut.
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  } finally {
    release.resolve();
  }

  await expect(ptt).toHaveText('Off');
  expect(rosterReads).toBe(1);
  expect(new URL(page.url()).searchParams.get('port')).toBe(port);
  await expect(page.getByRole('heading', { level: 1, name: 'Radio · RX audio', exact: true })).toBeVisible();
  await expect(gain).toHaveValue('3.75');
  await expect(page).toHaveURL('/?view=configuration&task=rx-audio&port=' + port);
  await expect(page.getByText('That port is unavailable. Showing the site.')).toHaveCount(0);
  expect(calls).toHaveLength(1);
});
