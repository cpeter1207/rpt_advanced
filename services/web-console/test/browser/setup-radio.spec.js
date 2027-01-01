import { expect, test } from './runner.js';
import { installFixture, openNavigationPage, openPortConfiguration, selectPortSetting } from './fixture.js';
import AxeBuilder from '@axe-core/playwright';

const api = '/api/v1';
const commissioning = api + '/commissioning/';
const session = commissioning + 'fixture-session/';
const ports = api + '/configuration/ports/';
const site = api + '/configuration/site/';
const changes = api + '/changes/';
const health = api + '/health/';
const portId = 'b6f44841-6d3c-47a6-9edd-e5d7ac956b2e';
const port = ports + portId + '/';
const effectivePort = port.replace('/configuration/', '/effective/');
const protocols = port + 'protocols/';
const phone = protocols + 'phone-patch/';
const link = href => ({ href });
const post = { requestBody: { content: { 'application/json': { schema: { type: 'object' } } } } };

const radio = {
  id: 'usb1', label: 'USB radio interface', serial: '1234', available: true,
  audio: { playback_channels: 2 },
  capabilities: { capture_gain: true, tx_a_gain: true, tx_b_gain: true, cos: true, ptt: true,
    dsp_squelch: true, dsp_ctcss: true, dcs: true }, control_pins: ['gpio1', 'gpio2'],
};

const standardPreset = { id: 'standard_usb', name: 'Standard USB interface', description: 'Confirm the wiring of your radio cable.' };
const shariPreset = { id: 'shari', name: 'SHARI / SA818', description: 'Factory wiring uses active-low hardware carrier detect.',
  prefer_hardware_cos: true };

async function installCommissioning(page, { interfaces = () => [radio], multiport = true, siteModeWritable = true, malformedSave = false, phonePatch = false,
  isActive = () => true, refuseStop = () => false, noiseState = () => 'passed', conflict, progress = () => undefined,
  transmitFailure = () => false, feedback = () => true, settings = {}, clearMeasurementOnStop = false,
  sa818Devices, sa818Readback, beforeSa818Program, beforeTransmitGain, beforeReference, beforeSignaling, beforeKeepalive, beforeMeasure,
  leaseSeconds = 60, onSessionRead, talkButton, dtmfObservations, ctcssPeak = () => 2400, portIdentity = {}, portModes,
  independentReceiverChecks = false, existing, commissioningResponse, omitPresetCatalog = false,
  publishPort = () => true, phoneWritable = true, linksOnlyRoster = false, advertiseSite = true,
  omitSelectedPreset = false } = {}) {
  const writes = [];
  let state = { save_state: 'idle', settings: { multiport, tone_output: 'shared', capture_gain: 500, tx_a_gain: 500, tx_b_gain: 500, ...settings },
    interface: radio, observations: independentReceiverChecks ? { dsp_squelch_verified: false, hardware_cos_verified: false } : {},
    lease_seconds: leaseSeconds, reference_heartbeat_seconds: 6,
    ...(sa818Devices && { sa818_devices: sa818Devices, sa818_channel: null }),
    ...(sa818Readback && { sa818_readback: null, sa818_read_status: 'idle' }),
    _links: { self: link(session) } };
  let revision = 1;
  const etag = () => '"session-' + revision + '"';
  const phoneSchema = { type: 'object', title: 'phone-patch', required: ['configuration'], properties: {
    configuration: { type: 'object', properties: {
      provider: { type: 'object', properties: { server: { type: 'string' }, username: { type: 'string' },
        port: { type: 'integer', minimum: 1, maximum: 65535 }, protocol: { type: 'string', enum: ['sip'] } } },
      credentials: { type: 'object', properties: { password: { type: 'string', writeOnly: true } } },
    } },
  } };
  await installFixture(page, { resources: {
    [api + '/']: { _links: { ...(advertiseSite && { 'rpt:site': link(site) }), 'rpt:ports': link(ports),
      'rpt:commissioning': link(commissioning), describedby: link(api + '/openapi.json'),
      ...(conflict && { 'rpt:health': link(health) }) } },
    [site]: { configuration: { name: 'Radio site', multiport }, _links: {} },
    [ports]: { configuration: { members: [] }, _links: { self: link(ports), item: [] } },
    [api + '/openapi.json']: { servers: [{ url: api }], paths: {
      '/commissioning/': { get: {}, post }, '/commissioning/{session}/': { get: {}, post, delete: {} },
      ...(phonePatch && { '/configuration/ports/{port}/protocols/phone-patch/': { get: {}, ...(phoneWritable && { post: {
        requestBody: { content: { 'application/hal+json': { schema: phoneSchema } } },
      } }) } }),
    } },
    ...(phonePatch && { [protocols]: { _links: { 'rpt:phone-patch': link(phone) } } }),
    ...(conflict && { [health]: { status: { historical_activation: conflict.activation } } }),
    ...(existing && {
      [effectivePort]: { effective: existing.effective ?? { name: existing.name, callsign: existing.callsign } },
      [port + 'radio/']: { _links: { 'rpt:effective': link(effectivePort + 'radio/') } },
      [effectivePort + 'radio/']: { effective: existing.radio },
    }),
  } });
  await page.route('**' + ports + '**', route => {
    const path = new URL(route.request().url()).pathname;
    const hasPort = existing || state.saved && publishPort();
    if (path === ports) return route.fulfill({ json: {
      ...(!linksOnlyRoster && { configuration: { members: hasPort ? [portId] : [] } }),
      _links: { self: link(ports), item: hasPort ? [link(port)] : [] },
    } });
    if (path === port && hasPort) return route.fulfill({ json: {
      id: portId, key: 'fixture-port', configuration: {
        name: state.saved ? state.settings.name : existing.name, callsign: state.saved ? state.settings.callsign : existing.callsign,
        enabled: true,
      },
      _links: { self: link(port), ...(phonePatch && { 'rpt:protocols': link(protocols) }),
        ...(existing && { 'rpt:commissioning': link(commissioning),
          ...(!existing.authoredOnly && { 'rpt:effective': link(effectivePort), 'rpt:radio': link(port + 'radio/') }) }) },
    } });
    return route.fallback();
  });
  if (phonePatch) await page.route('**' + phone, route => {
    const request = route.request();
    const headers = { ETag: '"phone-account-1"' };
    if (request.method() === 'GET') return route.fulfill({ headers, json: { configuration: { members: [] }, _links: { item: [] } } });
    expect(request.headers()['if-match']).toBe(headers.ETag);
    writes.push({ method: request.method(), path: phone, body: request.postDataJSON() });
    return route.fulfill({ status: 201, json: { _links: {} } });
  });
  await page.route('**' + site, route => route.fulfill({ json: {
    configuration: { name: 'Radio site', multiport: state.saved ? state.settings.multiport : multiport }, _links: {},
  } }));
  await page.route('**' + changes, route => route.fulfill({ json: { status: {
    desired_revision: 'test-2', active_revision: isActive() ? 'test-2' : 'test-1',
    historical_activation: isActive() ? 'confirmed' : 'pending', storage: 'ready',
  } } }));
  await page.route('**' + commissioning + '**', async route => {
    const request = route.request();
    const url = new URL(request.url());
    const method = request.method();
    const body = method === 'GET' ? undefined : request.postDataJSON();
    if (method !== 'GET') writes.push({ method, body });
    const override = await commissioningResponse?.({ method, path: url.pathname, body, state });
    if (override) return route.fulfill(override);
    if (method === 'GET') {
      if (url.pathname === session) onSessionRead?.();
      if (state.result?.kind === 'noise') state.result = { ...state.result, state: noiseState() };
      if (state.result) state.result = { ...state.result, ...progress(state.result.kind) };
      if (independentReceiverChecks && state.result?.state === 'passed') {
        if (state.result.kind === 'squelch') state.observations.dsp_squelch_verified = true;
        if (state.result.kind === 'cos') {
          state.observations.hardware_cos_verified = true;
          state.observations.hardware_cos_inverted = true;
        }
      }
      if (talkButton) state.observations = { ...state.observations, cos: talkButton() !== Boolean(state.settings.cos_inverted) };
      if (dtmfObservations && ['dtmf', 'dtmf_full'].includes(state.result?.kind)) {
        state.observations = { ...state.observations, ...dtmfObservations() };
      }
      if (state.result?.kind === 'ctcss') {
        const peak = ctcssPeak();
        state.observations = { ...state.observations, ctcss_detected: peak > 0, ctcss_decoder_peak_codes: peak };
      }
      return route.fulfill({ headers: { ETag: etag() },
        json: url.pathname === commissioning ? { interfaces: interfaces(), multiport, site_mode_writable: siteModeWritable,
          ...(portModes && { port_modes: portModes }),
          _links: { self: link(commissioning) } } : state });
    }
    const expected = url.pathname === commissioning ? undefined : etag();
    if (request.headers()['if-match'] !== expected) return route.fulfill({ status: 412, json: { error: 'precondition_failed' } });
    const action = url.pathname === commissioning ? 'acquire' : body?.action;
    if (conflict && conflict.action === action) return route.fulfill({ status: 409, json: { error: 'conflict' } });
    if (action === 'test' && transmitFailure()) return route.fulfill({ status: 503, json: { error: 'unavailable' } });
    if (body?.action === 'test' && body.signal === 'reference') await beforeReference?.();
    if (body?.action === 'test' && body.signal === 'signaling') await beforeSignaling?.();
    if (body?.action === 'keepalive') await beforeKeepalive?.();
    if (body?.action === 'measure') await beforeMeasure?.(body.kind);
    if (body?.action !== 'keepalive') revision++;
    if (method === 'DELETE') return route.fulfill({ status: 204 });
    if (url.pathname === commissioning) {
      state.interface = interfaces().find(device => device.id === body.interface_id) ?? radio;
      if (body.preset) {
        const preset = state.interface.presets.find(item => item.id === body.preset);
        state.interface = { ...state.interface, selected_preset: preset.id };
        if (preset.prefer_hardware_cos) state.settings = { ...state.settings, cos_source: 'hardware', cos_inverted: true };
        if (preset.radioless) state.settings = { ...state.settings, mode: 'simplex', tone_family: 'none', cos_source: 'hardware' };
        if (omitPresetCatalog) delete state.interface.presets;
        if (omitSelectedPreset) delete state.interface.selected_preset;
      }
      return route.fulfill({ status: 201, headers: { Location: session, ETag: etag() }, json: state });
    }
    if (body.action === 'program_sa818') {
      await beforeSa818Program?.();
      state = { ...state, sa818_channel: body.channel, sa818_readback: null, sa818_read_status: 'idle' };
    }
    if (body.action === 'read_sa818') {
      const channel = sa818Readback?.(body.device);
      state = { ...state, sa818_readback: channel ?? null, sa818_read_status: channel ? 'verified' : 'unavailable' };
    }
    if (body.action === 'use_sa818') {
      expect(state.sa818_readback?.device).toBe(body.device);
      state = { ...state, sa818_channel: state.sa818_readback };
    }
    if (body.action === 'settings') {
      if (body.settings.tx_a_gain != null || body.settings.tx_b_gain != null || body.settings.tx_signaling_level_dbfs != null) {
        await beforeTransmitGain?.(body.settings);
      }
      state = { ...state, settings: { ...state.settings, ...body.settings } };
      if (state.result?.kind === 'cos' && Object.hasOwn(body.settings, 'cos_inverted')) {
        state.observations = { ...state.observations, cos: state.settings.cos_inverted };
      }
    }
    if (body.action === 'measure') {
      state = { ...state, result: { kind: body.kind, state: body.kind === 'noise' ? noiseState() : 'passed',
        ...(body.kind === 'dtmf' && { received: ['1', 'A', 'D', '*'] }) } };
      if (body.kind === 'squelch' && progress(body.kind)?.state !== 'needs_verification') {
        state.settings = { ...state.settings, cos_source: 'dsp', deemphasis: true };
      }
      if (body.kind === 'cos') state.observations = { ...state.observations, cos: state.settings.cos_inverted };
      if (body.kind === 'voice') state.observations = { ...state.observations,
        voice_lufs: -23, voice_rms_dbfs: -24, voice_peak_dbfs: -10.5 };
    }
    if (body.action === 'test') state = { ...state, observations: { ...state.observations, ptt_requested: true, physical_ptt: feedback() } };
    if (body.action === 'stop') state = { ...state, ...(clearMeasurementOnStop && { result: undefined }),
      observations: { ...state.observations, ptt_requested: false, physical_ptt: feedback() == null ? null : refuseStop() } };
    if (body.action === 'save') {
      const saved = { created: portId, location: port, desired_revision: 'test-2',
        _links: { self: link(port), 'rpt:changes': link(changes) } };
      state = { ...state, save_state: 'saved', saved };
      if (malformedSave) return route.fulfill({ status: 201, contentType: 'application/hal+json', body: '{' });
      return route.fulfill({ status: 201, headers: { Location: port }, json: saved });
    }
    return route.fulfill({ headers: { ETag: etag() }, json: state });
  });
  await page.goto('/');
  if (existing) return { writes };
  await page.getByRole('button', { name: multiport ? 'Add Port' : 'Set Up Port', exact: true }).click();
  const dialog = page.getByRole('dialog');
  if (portIdentity) {
    await dialog.getByRole('textbox', { name: 'Callsign', exact: true }).fill(portIdentity.callsign ?? 'N0CALL');
    if (portIdentity.name) await dialog.getByRole('textbox', { name: 'Port display name', exact: true }).fill(portIdentity.name);
    if (portIdentity.operation) {
      await dialog.getByRole('combobox', { name: 'Radio operation', exact: true }).selectOption(portIdentity.operation);
    }
    const count = dialog.getByRole('radio', { name: multiport ? 'Multiple ports' : 'Single port', exact: true });
    if (await count.isVisible()) await count.check();
    await dialog.getByRole('button', { name: 'Next', exact: true }).click();
    await expect(dialog.getByRole('heading', { name: 'Choose and test a radio interface' })).toBeFocused();
  }
  return { dialog, writes };
}

test('Add Port in the Settings sidebar opens a new port wizard and Back returns to Settings', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const { writes } = await installCommissioning(page, {
    existing: { name: 'North simplex repeater', callsign: 'N0FIX', radio: {} },
  });
  await openNavigationPage(page, 'Controller Settings');
  const origin = page.url();
  const categories = page.getByRole('navigation', { name: 'Settings categories', exact: true });
  const heading = categories.getByRole('heading', { name: 'Ports', level: 2, exact: true });
  const toggle = heading.getByRole('button', { name: 'Ports', exact: true });
  await expect(heading).toBeVisible();
  await expect(toggle).toHaveAttribute('aria-expanded', 'false');
  await toggle.press('Enter');
  const add = categories.getByRole('button', { name: 'Add Port', exact: true });
  await add.press('Enter');
  const wizard = page.getByRole('dialog');
  await expect(wizard.getByRole('heading', { name: 'Identify the port', exact: true })).toBeVisible();
  await expect(wizard.getByRole('textbox', { name: 'Callsign', exact: true })).toHaveValue('');
  await wizard.getByRole('button', { name: 'Back', exact: true }).press('Enter');
  await expect(wizard).toHaveCount(0);
  await expect(page).toHaveURL(origin);
  await expect(add).toBeFocused();
  await expect(categories.getByRole('button', { name: 'North simplex repeater', exact: true })).toBeVisible();
  await page.goForward();
  await expect(wizard.getByRole('heading', { name: 'Identify the port', exact: true })).toBeVisible();
  await page.goBack();
  await expect(wizard).toHaveCount(0);
  await expect(add).toBeFocused();
  expect(writes).toEqual([]);
});

test('a saved port opens the first setup option, releases a cancelled session and saves back to that port', async ({ page }) => {
  const { writes } = await installCommissioning(page, {
    existing: { name: 'North simplex repeater', callsign: 'N0FIX', radio: { duplex_mode: 'half',
      parrot: { enabled: true, unlinked_only: true } } },
    interfaces: () => [], portModes: ['simplex', 'simplex_repeater', 'repeater'],
  });
  await openPortConfiguration(page, 'North simplex repeater');
  const categories = page.getByRole('navigation', { name: 'Settings categories' });
  await expect(categories.getByRole('button').first()).toHaveText('Port Setup Wizard');
  const panel = await selectPortSetting(page, 'Port Setup Wizard');
  const callsign = panel.getByRole('textbox', { name: 'Callsign', exact: true });
  const next = panel.getByRole('button', { name: 'Next', exact: true });
  const testInterface = panel.getByRole('button', { name: 'Test current interface', exact: true });
  const open = async () => {
    await next.click();
    await expect(panel.getByText(/testing temporarily takes this port off the air/i)).toBeVisible();
    await expect(panel.getByRole('combobox', { name: 'Radio interface', exact: true })).toHaveCount(0);
    await testInterface.click();
    await expect(panel.getByText(/Active interface.*USB radio interface/)).toBeVisible();
    await expect(next).toBeEnabled();
  };
  await expect(callsign).toHaveValue('N0FIX');
  await expect(panel.getByRole('textbox', { name: 'Port display name' })).toHaveValue('North simplex repeater');
  await expect(panel.getByRole('combobox', { name: 'Radio operation' })).toHaveValue('simplex_repeater');
  await expect(panel.getByRole('radio', { name: 'Multiple ports' })).toHaveCount(0);
  expect(writes).toEqual([]);
  await open();
  expect(writes[0]).toEqual({ method: 'POST', body: { existing_port: portId } });
  await panel.getByRole('button', { name: 'Cancel setup', exact: true }).click();
  await expect(callsign).toHaveValue('N0FIX');
  expect(writes.at(-1).method).toEqual('DELETE');
  expect(writes.some(({ body }) => body?.action === 'save')).toBe(false);

  await open();
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Review and save the port']) {
    await next.click();
    await expect(panel.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  await panel.getByRole('button', { name: 'Save port', exact: true }).click();
  const rerun = panel.getByRole('button', { name: 'Run the setup wizard again', exact: true });
  await expect(rerun).toBeFocused();
  await expect(rerun).toHaveAccessibleDescription('Port settings are active. Choose Home to monitor the port or select another category in Controller Settings to keep configuring it.');
  await rerun.click();
  await expect(callsign).toHaveValue('N0FIX');
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
  expect(writes.filter(({ body }) => body?.existing_port === portId)).toHaveLength(2);
  expect(writes.some(({ body }) => body?.settings && 'multiport' in body.settings)).toBe(false);
});

test('commissioning keeps step context, form help, and touch controls usable in compact layouts', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 });
  const { dialog } = await installCommissioning(page, { portIdentity: null });
  const identity = dialog.getByRole('heading', { name: 'Identify the port', exact: true });
  const iface = dialog.getByRole('heading', { name: 'Choose and test a radio interface', exact: true });
  const callsign = dialog.getByRole('textbox', { name: 'Callsign', exact: true });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  const noHorizontalOverflow = () => dialog.evaluate(modal => modal.scrollWidth === modal.clientWidth);
  const accessibility = () => new AxeBuilder({ page }).include('dialog[open]')
    .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
  await expect(identity).toBeFocused();
  await expect(identity).toHaveAccessibleDescription(/Step.*1/);
  await expect(callsign).toHaveAccessibleDescription(/up to 16 letters, numbers, slashes, or hyphens/i);
  const field = await callsign.evaluate(input => {
    const rect = input.getBoundingClientRect();
    return { height: rect.height, fromLabelTop: rect.top - input.labels[0].getBoundingClientRect().top };
  });
  expect(field.height).toBeGreaterThanOrEqual(48);
  expect(field.fromLabelTop).toBeGreaterThan(16);
  expect((await next.boundingBox()).height).toBeGreaterThanOrEqual(48);
  expect(await noHorizontalOverflow()).toBe(true);
  const identityAudit = await accessibility();
  expect(identityAudit.violations).toEqual([]);
  await callsign.fill('N0CALL?');
  await next.click();
  await expect(callsign).toBeFocused();
  expect(await callsign.evaluate(input => input.validity.patternMismatch)).toBe(true);
  await callsign.fill('N0CALL');
  await next.click();
  await expect(iface).toBeFocused();
  await expect(iface).toHaveAccessibleDescription(/Step.*2/);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByRole('combobox', { name: 'Receiver squelch source' })).toBeVisible();
  expect(await noHorizontalOverflow()).toBe(true);
  await page.setViewportSize({ width: 640, height: 320 });
  expect(await noHorizontalOverflow()).toBe(true);
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(identity).toBeFocused();
  await expect(callsign).toHaveValue('N0CALL');
  expect((await accessibility()).violations).toEqual([]);
});

test('commissioning confirms shared USB wiring and programs SHARI frequency before testing', async ({ page }) => {
  const acknowledge = Promise.withResolvers();
  const device = '/dev/serial/by-path/fixture-sa818';
  const { dialog, writes } = await installCommissioning(page, {
    sa818Devices: [device], sa818Readback: () => undefined, beforeSa818Program: () => acknowledge.promise,
    portIdentity: { callsign: 'N0TEST', operation: 'repeater' },
    progress: kind => kind === 'squelch' ? { state: 'needs_verification' } : undefined,
    interfaces: () => [{ ...radio, presets: [standardPreset, shariPreset],
      usb_identity: { vendor_id: '0d8c', product_id: '0013', manufacturer: 'C-Media', product: 'USB Audio Device' },
      capabilities: { ...radio.capabilities, external_ctcss: false } }],
    settings: { rx_ctcss_inverted: false, rx_ctcss_source: 'dsp', rx_ctcss_hz: 100, tx_preemphasis: false },
  });
  await expect(dialog.getByText(/0d8c:0013/)).toBeVisible();
  const setup = dialog.getByRole('button', { name: 'Test interface', exact: true });
  await expect(setup).toBeDisabled();
  expect(writes).toEqual([]);
  await dialog.getByRole('combobox', { name: 'Interface wiring profile' }).selectOption('shari');
  await expect(dialog.getByText(shariPreset.description)).toBeVisible();

  await setup.click();
  await expect(dialog.getByText(/Confirmed wiring profile.*SHARI/)).toBeVisible();
  expect(writes[0].body).toEqual({ interface_id: 'usb1', preset: 'shari' });
  const live = dialog.getByRole('group', { name: 'Receiver status' });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  const frequency = dialog.getByLabel('Node receive frequency (MHz)', { exact: true });
  const offset = dialog.getByLabel('Transmit offset (MHz)', { exact: true });
  const program = dialog.getByRole('button', { name: 'Program radio', exact: true });
  const useExisting = dialog.getByRole('button', { name: 'Use programmed frequencies', exact: true });
  const tests = () => writes.filter(({ body }) => ['measure', 'test'].includes(body?.action));
  await expect(live).toHaveCount(0);
  await expect(next).toBeDisabled();
  await expect(program).toBeDisabled();
  await expect(dialog.getByText(/read did not return the programmed frequencies/)).toBeVisible();
  await expect(useExisting).toBeDisabled();
  expect(writes.find(({ body }) => body?.action === 'read_sa818')?.body).toEqual({ action: 'read_sa818', device });
  expect(tests()).toEqual([]);
  await frequency.fill('446.0000');
  await offset.fill('-5.0000');
  await expect(dialog.getByText(/Node transmit frequency.*441\.0000.*MHz/)).toBeVisible();
  const programmingPort = dialog.getByRole('combobox', { name: /Radio programming port/ });
  await expect(programmingPort).toHaveValue(device);
  await expect(useExisting).toBeDisabled();
  try {
    await program.click();
    await expect.poll(() => writes.find(({ body }) => body?.action === 'program_sa818')?.body.channel).toEqual({
      device, rx_hz: 446_000_000, offset_hz: -5_000_000, bandwidth: 'wide', squelch: 4, rx_tone: '0000', tx_tone: '0000',
    });
    await expect(live).toHaveCount(0);
    await expect(next).toBeDisabled();
    expect(tests()).toEqual([]);
  } finally {
    acknowledge.resolve();
  }

  await expect(dialog.getByText('The radio accepted the channel settings.')).toBeVisible();
  await expect(frequency).toBeDisabled();
  await expect(offset).toBeDisabled();
  await expect(live).toContainText('Active low (inverted)');
  await expect(dialog.getByLabel('Apply transmit pre-emphasis')).toBeChecked();
  await expect(dialog.getByLabel('Apply receive de-emphasis')).toBeChecked();
  await expect(next).toBeEnabled();
  expect(tests().map(({ body }) => body.kind)).toEqual(['noise', 'squelch', 'cos']);
  const beforeSimplex = writes.length;
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Identify the port' })).toBeFocused();
  await expect(dialog.getByRole('textbox', { name: 'Callsign', exact: true })).toHaveValue('N0TEST');
  await dialog.getByRole('combobox', { name: 'Radio operation', exact: true }).selectOption('simplex');
  await next.click();
  await expect(offset).toHaveValue('0.0000');
  await expect(offset).toHaveAttribute('readonly', '');
  await expect(dialog.getByText(/program a zero-offset channel/i)).toBeVisible();
  await expect(useExisting).toBeDisabled();
  await expect(next).toBeDisabled();
  await expect(live).toHaveCount(0);
  expect(writes.slice(beforeSimplex).some(({ body }) => ['measure', 'test', 'program_sa818'].includes(body?.action))).toBe(false);
  await program.click();
  await expect(next).toBeEnabled();
  const modeWrite = writes.findIndex(({ body }, index) => index >= beforeSimplex && body?.settings?.mode === 'simplex');
  const zeroProgram = writes.findIndex(({ body }) => body?.action === 'program_sa818' && body.channel.offset_hz === 0);
  expect(modeWrite).toBeGreaterThanOrEqual(beforeSimplex);
  expect(zeroProgram).toBeGreaterThan(modeWrite);
  await next.click();
  expect(writes.slice(zeroProgram + 1).filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind))
    .toEqual(['noise', 'squelch', 'cos']);
  await dialog.getByLabel('Squelch type').selectOption('ctcss');
  await dialog.getByLabel('Require signaling on receive').check();
  const source = dialog.getByRole('combobox', { name: 'Receive CTCSS source' });
  await expect(source).toHaveValue('dsp');
  await expect(source.getByRole('option', { name: /External/ })).toHaveCount(0);
  await next.click();
  await expect(dialog.getByText(/If the receiver requires a CTCSS or DCS tone, use that tone on the test radio/)).toBeVisible();
});

test('commissioning manually selects an SA818 serial port and gates testing after uncertain programming', async ({ page }) => {
  const devices = ['/dev/serial/by-path/left', '/dev/serial/by-path/right'];
  const preset = { device: devices[1], rx_hz: 146_520_000, offset_hz: 0,
    bandwidth: 'wide', squelch: 4, rx_tone: '0000', tx_tone: '0000' };
  let refuseProgram = true;
  let invalidProgram = true;
  let failReadback = false;
  let unavailableAfterProgram = false;
  const { dialog, writes } = await installCommissioning(page, { sa818Devices: devices,
    sa818Readback: device => device === preset.device ? preset : undefined,
    commissioningResponse: ({ body, method, path, state }) => {
      if (failReadback && method === 'GET' && path === session) {
        failReadback = false;
        return { status: 500, json: {} };
      }
      if (body?.action !== 'program_sa818') return;
      if (invalidProgram) return { status: 422, json: { error: 'invalid_request' } };
      state.sa818_program_uncertain = refuseProgram;
      if (refuseProgram) {
        failReadback = unavailableAfterProgram;
        return { status: 503, json: {} };
      }
    } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await expect(next).toBeEnabled();
  await dialog.getByRole('checkbox', { name: 'This interface uses an SA818 radio' }).check();
  const read = dialog.getByRole('button', { name: 'Read programmed frequencies' });
  const program = dialog.getByRole('button', { name: 'Program radio', exact: true });
  await expect(read).toBeDisabled();
  await dialog.getByRole('combobox', { name: 'Radio programming port' }).selectOption(devices[1]);
  await read.click();
  await expect(dialog.getByText(/The radio reports.*146\.5200/)).toBeVisible();
  await dialog.getByText('Bandwidth, squelch, and radio tones', { exact: true }).click();
  await dialog.getByRole('combobox', { name: 'Bandwidth', exact: true }).selectOption('narrow');
  await dialog.getByRole('combobox', { name: 'Radio squelch', exact: true }).selectOption('3');
  await dialog.getByRole('combobox', { name: 'Receive signaling', exact: true }).selectOption('0001');
  await dialog.getByRole('combobox', { name: 'Transmit signaling', exact: true }).selectOption('dcs');
  const code = dialog.getByRole('textbox', { name: /DCS code with polarity/ });
  await code.fill('25n');
  await expect(program).toBeDisabled();
  await code.fill('025i');
  await program.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(dialog.getByText(/could not confirm programming/)).toHaveCount(0);
  await expect(program).toBeEnabled();
  invalidProgram = false;
  await program.click();
  await expect(dialog.getByText(/could not confirm programming/).first()).toBeVisible();
  await expect(next).toBeDisabled();
  await expect(dialog.getByRole('button', { name: 'Use programmed frequencies', exact: true })).toBeDisabled();
  const programs = () => writes.filter(({ body }) => body?.action === 'program_sa818');
  expect(programs()[0].body.channel).toEqual({ ...preset, rx_tone: '0001', tx_tone: '025I', bandwidth: 'narrow', squelch: 3 });
  unavailableAfterProgram = true;
  await program.click();
  await expect(dialog.getByText(/could not confirm programming/).first()).toBeVisible();
  await expect(program).toBeEnabled();
  refuseProgram = false;
  await program.click();
  await expect(next).toBeEnabled();
  expect(programs()).toHaveLength(4);
});

test('commissioning waits for an explicit serial port when it identifies an SA818 with several candidates', async ({ page }) => {
  const devices = ['/dev/serial/by-path/a', '/dev/serial/by-path/b'];
  const { dialog, writes } = await installCommissioning(page, { sa818Devices: devices, sa818Readback: () => undefined,
    omitSelectedPreset: true, interfaces: () => [{ ...radio, presets: [shariPreset], recommended_preset: shariPreset.id,
      usb_identity: { product: 'SHARI' } }] });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const programPort = dialog.getByRole('combobox', { name: 'Radio programming port' });
  await expect(programPort).toHaveValue('');
  const read = dialog.getByRole('button', { name: 'Read programmed frequencies' });
  await expect(read).toBeDisabled();
  expect(writes.some(({ body }) => ['read_sa818', 'measure'].includes(body?.action))).toBe(false);
  await programPort.selectOption(devices[1]);
  await read.click();
  await expect(dialog.getByText(/read did not return the programmed frequencies/)).toBeVisible();
  expect(writes.find(({ body }) => body?.action === 'read_sa818')?.body.device).toBe(devices[1]);
});

test('commissioning uses only verified SA818 readback to accept the existing frequencies', async ({ page }) => {
  const device = '/dev/serial/by-path/fixture-sa818';
  const channel = { device, rx_hz: 446_000_000, offset_hz: -5_000_000,
    bandwidth: 'narrow', squelch: 2, rx_tone: '0012', tx_tone: '0000' };
  const { dialog, writes } = await installCommissioning(page, {
    sa818Devices: [device], sa818Readback: selected => selected === device ? channel : undefined,
    interfaces: () => [{ ...radio, presets: [shariPreset], recommended_preset: shariPreset.id }],
    portModes: ['simplex', 'simplex_repeater', 'repeater'],
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const useExisting = dialog.getByRole('button', { name: 'Use programmed frequencies', exact: true });
  const frequency = dialog.getByRole('textbox', { name: 'Node receive frequency (MHz)', exact: true });
  const offset = dialog.getByRole('textbox', { name: 'Transmit offset (MHz)', exact: true });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await expect(dialog.getByText(/program a zero-offset channel/i)).toBeVisible();
  await expect(offset).toHaveValue('0.0000');
  await expect(offset).toHaveAttribute('readonly', '');
  await expect(useExisting).toBeDisabled();
  const back = dialog.getByRole('button', { name: 'Back', exact: true });
  const mode = dialog.getByRole('combobox', { name: 'Radio operation', exact: true });
  await back.click();
  await expect(mode.getByRole('option')).toHaveText(['Simplex', 'Simplex repeater', 'Duplex']);
  await mode.selectOption('simplex_repeater');
  await next.click();
  await expect(offset).toHaveValue('0.0000');
  await expect(offset).toHaveAttribute('readonly', '');
  await expect(useExisting).toBeDisabled();
  expect(writes.some(({ body }) => body?.settings?.mode === 'simplex_repeater')).toBe(true);
  await back.click();
  await mode.selectOption('repeater');
  await next.click();
  await expect(offset).toHaveValue('-5.0000');
  await expect(useExisting).toBeEnabled();
  await expect(next).toBeDisabled();
  await expect(frequency).toHaveValue('446.0000');
  expect(writes.filter(({ body }) => ['read_sa818', 'measure', 'test'].includes(body?.action)).map(({ body }) => body))
    .toEqual([{ action: 'read_sa818', device }]);
  await frequency.fill('442.0000');
  await useExisting.click();
  await expect(dialog.getByText('Existing frequencies confirmed for testing.')).toBeVisible();
  await expect(frequency).toHaveValue('446.0000');
  await expect.poll(() => writes.find(({ body }) => body?.action === 'measure')?.body.kind).toBe('noise');
  expect(writes.filter(({ body }) => ['use_sa818', 'program_sa818'].includes(body?.action)).map(({ body }) => body))
    .toEqual([{ action: 'use_sa818', device }]);
});

test('commissioning verifies a HotSpotRadio USB after its separate channel programming', async ({ page }) => {
  const hotSpotUsb = { id: 'hot_spot_radio_usb', name: 'HotSpotRadio USB',
    external_channel_programming: true, prefer_hardware_cos: true,
    description: 'Program the radio separately, then reconnect in audio mode.' };
  const { dialog, writes } = await installCommissioning(page, {
    sa818Devices: ['/dev/serial/by-path/unrelated-device'], sa818Readback: () => undefined,
    interfaces: () => [{ ...radio, presets: [hotSpotUsb], recommended_preset: hotSpotUsb.id,
      usb_identity: { vendor_id: 3468, product_id: 18, product: 'SA818' } }],
  });
  await expect(dialog.getByText(hotSpotUsb.description, { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect.poll(() => writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind))
    .toEqual(['noise', 'squelch']);
  await expect(dialog.getByRole('button', { name: 'Use programmed frequencies', exact: true })).toHaveCount(0);
  expect(writes.some(({ body }) => body?.action === 'read_sa818')).toBe(false);
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
});

test('commissioning labels a recommended wiring profile without acquiring it until Test interface', async ({ page }) => {
  const aioc = { id: 'aioc', name: 'AIOC' };
  const { dialog, writes } = await installCommissioning(page, {
    interfaces: () => [{ ...radio, presets: [standardPreset, aioc], recommended_preset: aioc.id,
      usb_identity: { vendor_id: 4617, product_id: 29576, manufacturer: 'AIOC' } }],
  });
  await expect(dialog.getByText(/Suggested wiring profile.*AIOC/)).toBeVisible();
  const chooser = dialog.getByRole('combobox', { name: 'Interface wiring profile' });
  await expect(chooser).toHaveValue(aioc.id);
  expect(writes).toEqual([]);
  await chooser.selectOption('standard_usb');
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByText(/Confirmed wiring profile.*Standard USB interface/)).toBeVisible();
  expect(writes[0].body).toEqual({ interface_id: 'usb1', preset: 'standard_usb' });
});

test('commissioning tests a radio-less talk button, speaker, and microphone without radio controls', async ({ page }) => {
  const allScan = { id: 'all_scan_radioless', name: 'AllScan UCI120 / ANR100 (radio-less)', radioless: true };
  let talkInputHigh = false;
  let voice = { state: 'waiting', prompt: 'key_radio' };
  let speakerUnavailable = true;
  const { dialog, writes } = await installCommissioning(page, {
    interfaces: () => [{ ...radio, presets: [allScan, standardPreset], capabilities: { ...radio.capabilities,
      ptt: false, dsp_squelch: false, dsp_ctcss: false, dcs: false } }],
    feedback: () => null,
    transmitFailure: () => speakerUnavailable,
    omitPresetCatalog: true,
    portIdentity: { name: 'Club desk', operation: 'repeater' },
    talkButton: () => talkInputHigh,
    progress: kind => kind === 'voice' ? voice : undefined,
    settings: { cos_inverted: false, tx_preemphasis: false, rx_gain_db: 0 },
  });
  await dialog.getByRole('combobox', { name: 'Interface wiring profile' }).selectOption(allScan.id);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  expect(writes[0].body).toEqual({ interface_id: 'usb1', preset: allScan.id });
  const talk = dialog.getByRole('group', { name: 'Talk button', exact: true });
  await expect(talk.getByText('Released', { exact: true })).toBeVisible();
  talkInputHigh = true;
  await expect(talk.getByText('Pressed', { exact: true })).toBeVisible();
  await talk.getByRole('checkbox', { name: 'Invert talk button polarity' }).check();
  await talk.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  await expect(talk.getByText('Released', { exact: true })).toBeVisible();
  expect(writes.find(({ body }) => body?.settings?.cos_inverted)?.body.settings).toEqual({ cos_inverted: true });
  await expect(dialog.getByLabel('Apply transmit pre-emphasis')).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Test transmit', exact: true })).toHaveCount(0);
  await expect(dialog.getByText(/service monitor|Receiver status/i)).toHaveCount(0);
  expect(writes.some(({ body }) => body?.action === 'measure')).toBe(false);

  const speaker = dialog.getByRole('button', { name: 'Test speaker', exact: true });
  await speaker.click();
  await expect(dialog.getByRole('alert')).toContainText('The controller could not start the speaker test.');
  speakerUnavailable = false;
  await speaker.focus();
  await page.keyboard.press('Space');
  await expect(speaker).toHaveAttribute('aria-pressed', 'true');
  await expect(dialog.getByRole('status').filter({ hasText: 'Speaker test playing.' })).toBeVisible();
  const speakerGain = dialog.getByRole('slider', { name: /^Speaker gain/ });
  await speakerGain.press('ArrowRight');
  await expect.poll(() => writes.find(({ body }) => body?.settings?.tx_a_gain === 501)?.body.settings)
    .toEqual({ tx_a_gain: 501 });
  await speaker.focus();
  await page.keyboard.press('Space');
  await expect(speaker).toHaveAttribute('aria-pressed', 'false');
  await expect(speaker).toBeFocused();
  await expect(dialog.getByRole('status').filter({ hasText: 'Speaker test stopped.' })).toBeVisible();

  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Microphone calibration' })).toBeFocused();
  await expect(dialog.getByText(/hold the talk button and aim for at least 30 seconds.*keep speaking longer/i)).toBeVisible();
  await expect(dialog.getByRole('combobox', { name: 'Radio operation' })).toHaveCount(0);
  await expect(dialog.getByRole('combobox', { name: 'Squelch type' })).toHaveCount(0);
  await expect(dialog.getByText(/check the receive and transmit frequencies/i)).toHaveCount(0);
  const microphoneInput = dialog.getByRole('slider', { name: /^Microphone input level/ });
  await microphoneInput.press('ArrowLeft');
  await expect(microphoneInput).toHaveValue('499');
  const microphoneGain = dialog.getByRole('slider', { name: /^Microphone gain/ });
  await microphoneGain.press('ArrowRight');
  await expect(microphoneGain).toHaveValue('0.1');
  await dialog.getByRole('button', { name: 'Start check', exact: true }).click();
  await expect(dialog.getByText('Press and hold the talk button.', { exact: true })).toBeVisible();
  await expect(microphoneInput).toBeDisabled();
  await expect(microphoneGain).toBeDisabled();
  const inputWrite = writes.findIndex(({ body }) => body?.settings?.capture_gain === 499 && body.settings.rx_gain_db === 0.1);
  expect(inputWrite).toBeGreaterThan(-1);
  expect(writes.findIndex(({ body }) => body?.kind === 'voice')).toBeGreaterThan(inputWrite);
  voice = { state: 'running', prompt: 'record_voice' };
  await expect(dialog.getByText('Speak normally while holding the talk button.', { exact: true })).toBeVisible();
  await expect(microphoneInput).toBeDisabled();
  await expect(microphoneGain).toBeDisabled();
  voice = { state: 'running', prompt: 'confirm_voice' };
  await expect(dialog.getByRole('status').filter({ hasText: 'The microphone level is in range.' }))
    .toHaveText('The microphone level is in range. You can release the talk button now or keep speaking for a more accurate setting.');
  voice = { state: 'passed' };
  await expect(dialog.getByText('Verified', { exact: true })).toBeVisible();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Review and save the port' })).toBeFocused();
  await expect(dialog.getByRole('heading', { name: 'Review and save the port' })).toHaveAccessibleDescription(/Step.*4.*of.*4/);
  await expect(dialog.getByRole('listitem')).toHaveText(['Microphone calibration · Verified', 'Speaker test · Run']);
  await expect(dialog.getByRole('button', { name: /test|verify|check/i })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Save port', exact: true }).click();
  await expect(dialog.getByText('Port settings are active.', { exact: true })).toBeVisible();
  expect(writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind)).toEqual(['voice']);
  expect(writes.filter(({ body }) => body?.action === 'test').map(({ body }) => body.signal)).toEqual(['reference', 'reference']);
  expect(writes.find(({ body }) => body?.settings?.name === 'Club desk')?.body.settings).toMatchObject({ callsign: 'N0CALL' });
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
});

test('commissioning explains a separate control path without acquiring or showing a claimed interface', async ({ page }) => {
  const controlNote = 'This interface needs a separate serial PTT binding.';
  const { dialog, writes } = await installCommissioning(page, {
    interfaces: () => [{ ...radio, control_note: controlNote },
      { ...radio, id: 'claimed', label: 'Claimed radio', available: false }],
  });
  await expect(dialog.getByText(controlNote)).toBeVisible();
  await expect(dialog.getByRole('option', { name: 'Claimed radio' })).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Test interface', exact: true })).toBeDisabled();
  expect(writes).toEqual([]);
});

test('commissioning saves dedicated external CTCSS polarity independently of hardware COS', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, {
    interfaces: () => [{ ...radio, capabilities: { ...radio.capabilities, external_ctcss: true } }],
    noiseState: () => 'needs_verification',
    settings: { cos_source: 'hardware', cos_inverted: false, cos_pin: 'gpio1', rx_ctcss_inverted: false,
      rx_ctcss_source: 'external', rx_ctcss_hz: 100 },
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await next.click();
  await dialog.getByLabel('Squelch type').selectOption('ctcss');
  await dialog.getByLabel('Require signaling on receive').check();
  const source = dialog.getByRole('combobox', { name: 'Receive CTCSS source' });
  await expect(source).toHaveValue('external');
  await source.selectOption('dsp');
  await source.selectOption('external');
  await expect(dialog.getByText(/dedicated CTCSS input/)).toBeVisible();
  await dialog.getByRole('checkbox', { name: 'Invert receive CTCSS input' }).check();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeVisible();
  const saved = writes.find(({ body }) => body?.settings?.rx_ctcss_source === 'external').body.settings;
  expect(saved).toMatchObject({ rx_ctcss_source: 'external', rx_ctcss_inverted: true });
  expect(saved).not.toHaveProperty('cos_inverted');
  expect(saved).not.toHaveProperty('cos_pin');
});

test('commissioning chooses single port for one available interface and stops the test before moving on', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { interfaces: () => [radio,
    { ...radio, id: 'claimed', label: 'Already assigned', available: false }] });
  await expect(dialog.getByRole('heading', { name: 'Choose and test a radio interface' })).toBeFocused();
  await expect(dialog.getByRole('option', { name: 'Already assigned' })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect.poll(() => writes.filter(({ method }) => method === 'POST').map(({ body }) => body)).toContainEqual({ interface_id: 'usb1' });
  await dialog.getByRole('button', { name: 'Test transmit', exact: true }).click();
  await expect(dialog.getByText('PTT requested')).toBeVisible();
  await expect(dialog.getByText('Physical PTT feedback')).toBeVisible();
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Configure the port' })).toBeFocused();
  const actions = writes.map(({ body }) => body?.action);
  expect(actions.indexOf('test')).toBeGreaterThan(-1);
  expect(actions.indexOf('stop')).toBeGreaterThan(actions.indexOf('test'));
});

test('commissioning identifies the port before discovery and keeps the site port count choice', async ({ page }) => {
  let discovered = [];
  const { dialog, writes } = await installCommissioning(page, { interfaces: () => discovered, portIdentity: null });
  await expect(dialog.getByRole('heading', { name: 'Identify the port', exact: true })).toBeFocused();
  await expect(dialog.getByRole('combobox', { name: 'Radio operation', exact: true })).toHaveValue('simplex');
  await dialog.getByRole('radio', { name: 'Multiple ports', exact: true }).check();
  await dialog.getByRole('textbox', { name: 'Callsign', exact: true }).fill('N0CALL');
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Choose and test a radio interface' })).toBeFocused();
  await expect(dialog.getByRole('button', { name: 'Set up a SharkRF M1KE', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();
  await expect(dialog.getByRole('button', { name: 'Choose a device manually' })).toBeVisible();
  discovered = [radio, { ...radio, id: 'usb2', serial: '5678' }];
  await dialog.getByRole('button', { name: 'Check again', exact: true }).click();
  await expect(dialog.getByRole('option', { name: /USB radio interface.*1234/i })).toBeAttached();
  await expect(dialog.getByRole('option', { name: /USB radio interface.*5678/i })).toBeAttached();
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(dialog.getByRole('radio', { name: 'Multiple ports', exact: true })).toBeChecked();
  await expect(dialog.getByRole('textbox', { name: 'Callsign', exact: true })).toHaveValue('N0CALL');
  expect(writes).toEqual([]);
});

test('commissioning preserves the site mode when the operator cannot change it', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { siteModeWritable: false, multiport: false });
  await expect(dialog.getByRole('heading', { name: 'Choose and test a radio interface' })).toBeFocused();
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Configure the port' })).toBeFocused();
  expect(writes.some(({ body }) => body?.settings?.multiport !== undefined)).toBe(false);
});

test('closing setup from identity leaves hardware unclaimed and a missing port count blocks advance', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { portIdentity: null,
    interfaces: () => [radio, { ...radio, id: 'usb2', label: 'Spare radio' }] });
  await dialog.getByRole('textbox', { name: 'Callsign', exact: true }).fill('N0SITE');
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeDisabled();
  await dialog.locator('form').dispatchEvent('submit');
  await expect(dialog.getByRole('heading', { name: 'Identify the port' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(writes).toEqual([]);
});

test('commissioning announces receiver and transmit prompts in one stable live region', async ({ page }) => {
  await page.addInitScript(() => {
    globalThis.spokenSetup = [];
    Object.defineProperty(globalThis, 'SpeechSynthesisUtterance', { value: class {
      constructor(text) { this.text = text; }
    } });
    Object.defineProperty(globalThis, 'speechSynthesis', { value: {
      speak(utterance) { globalThis.spokenSetup.push(utterance.text); }, cancel() {},
    } });
  });
  let sq = { state: 'running', prompt: 'wait_for_idle' };
  const { dialog } = await installCommissioning(page, { progress: kind => kind === 'squelch'
    ? sq : undefined });
  const spoken = () => page.evaluate(() => globalThis.spokenSetup);
  const prompt = dialog.locator('[role="status"][aria-live="polite"][aria-atomic="true"]');
  await expect(prompt).toBeEmpty();
  const original = await prompt.elementHandle();
  await expect(dialog.getByRole('checkbox', { name: 'Speak setup instructions' })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(prompt).toHaveText('Leave the test radio unkeyed while the receiver settles.');
  sq = { ...sq, prompt: 'key_radio' };
  await expect(prompt).toHaveText('Key the test radio now without speaking.');
  sq = { ...sq, prompt: 'unkey_radio' };
  await expect(prompt).toHaveText('Release the test radio’s push-to-talk now.');

  sq = { state: 'passed', prompt: null };
  const toggle = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await toggle.click();
  await expect(prompt).toHaveText('Physical transmit feedback confirms the radio keyed.');
  await toggle.click();
  await expect(prompt).toHaveText('Physical transmit feedback confirms the radio unkeyed.');
  expect(await prompt.evaluate((element, first) => element === first, original)).toBe(true);
  expect(await spoken()).toEqual([]);
});

test('commissioning configures receive CTCSS independently of transmit DCS', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { settings: { rx_tone_family: 'none', tx_tone_family: 'none' } });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await next.click();
  const receive = dialog.getByRole('group', { name: 'Receive signaling', exact: true });
  const transmit = dialog.getByRole('group', { name: 'Transmit signaling', exact: true });
  const receiveType = receive.getByRole('combobox', { name: 'Signaling type', exact: true });
  const transmitType = transmit.getByRole('combobox', { name: 'Signaling type', exact: true });
  await expect(receiveType.getByRole('option')).toHaveText(['Carrier', 'CTCSS', 'DCS']);
  await expect(transmitType.getByRole('option')).toHaveText(['None', 'CTCSS', 'DCS']);
  await receiveType.selectOption('ctcss');
  const receiveTone = receive.getByRole('combobox', { name: 'CTCSS frequency (Hz)' });
  await receiveTone.selectOption('100');
  await receiveTone.selectOption('');
  await expect(receiveTone).toHaveValue('');
  await receiveTone.selectOption('100');
  await transmitType.selectOption('dcs');
  await transmit.getByRole('combobox', { name: 'DCS code', exact: true }).selectOption('023');
  await transmit.getByRole('combobox', { name: 'DCS polarity' }).selectOption('I');
  await expect(receiveType).toHaveValue('ctcss');
  await expect(receive.getByRole('combobox', { name: 'CTCSS frequency (Hz)' })).toHaveValue('100');
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeFocused();
  const saveSettings = writes.find(({ body }) => body?.settings?.rx_tone_family === 'ctcss').body.settings;
  expect(saveSettings).toMatchObject({ rx_tone_family: 'ctcss', tx_tone_family: 'dcs', rx_ctcss_hz: 100, tx_dcs_code: '023I' });
  expect(saveSettings).not.toHaveProperty('tone_family');
  await next.click();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive CTCSS calibration' })).toBeFocused();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Set transmit signaling level' })).toBeFocused();
  await expect(dialog.getByText(/configured tone or code with program audio muted/)).toBeVisible();
  await next.click();
  const summary = dialog.getByRole('region', { name: 'Port settings to save' });
  await expect(summary).toContainText(/Receive signaling.*CTCSS.*100.*Hz/);
  await expect(summary).toContainText(/Transmit signaling.*DCS.*023I/);
});

test('commissioning separates pending carrier polarity from the applied live qualifier', async ({ page }) => {
  const { dialog } = await installCommissioning(page, { noiseState: () => 'running',
    settings: { cos_source: 'hardware', cos_inverted: true, cos_pin: 'gpio1' } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const applied = dialog.getByRole('group', { name: 'Receiver status' });
  await expect(applied).toContainText('Hardware carrier detect');
  await expect(applied).toContainText('Active low (inverted)');
  const pin = dialog.getByRole('combobox', { name: 'Carrier detect input', exact: true });
  await pin.selectOption('gpio2');
  await pin.selectOption('');
  await expect(pin).toHaveValue('');
  await dialog.getByRole('checkbox', { name: 'Apply receive de-emphasis', exact: true }).check();
  await dialog.getByRole('checkbox', { name: 'Invert carrier detect', exact: true }).uncheck();
  await expect(applied).toContainText('Active low (inverted)');
  await expect(applied).toContainText('Receive changes are pending');
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  await expect(applied).toContainText('Active high (normal)');
  await dialog.getByRole('combobox', { name: 'Receiver squelch source', exact: true }).selectOption('dsp');
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  await expect(applied).toContainText('DSP squelch');
  await expect(applied).not.toContainText(/Active (high|low)/);
});

test('commissioning updates the temporary hardware carrier reading without stopping the check', async ({ page }) => {
  let cosState = 'running';
  const { dialog, writes } = await installCommissioning(page, { noiseState: () => 'running',
    settings: { cos_source: 'dsp', cos_inverted: false }, progress: kind => kind === 'cos'
      ? { state: cosState, prompt: 'open_squelch' } : undefined });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await dialog.getByRole('button', { name: 'Check carrier detect', exact: true }).click();
  const live = dialog.getByRole('group', { name: 'Receiver status' });
  await expect(live).toContainText('Carrier absent');
  await expect(live).toContainText('Active high (normal)');
  await dialog.getByRole('checkbox', { name: 'Invert carrier detect', exact: true }).check();
  await expect(live).toContainText('Carrier absent');
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  await expect(live).toContainText('Carrier present');
  await expect(live).toContainText('Active low (inverted)');
  await expect(live).toContainText(/Active squelch source.*DSP squelch/);
  const probe = writes.findIndex(({ body }) => body?.kind === 'cos');
  expect(writes.slice(probe + 1).map(({ body }) => body?.action)).toEqual(['settings']);
  cosState = 'passed';
  await expect(dialog.getByRole('button', { name: 'Check carrier detect' })).toBeDisabled();
  await expect(dialog.getByRole('combobox', { name: 'Receiver squelch source' })).toBeEnabled();
});

test('commissioning locks the standing hardware qualifier after a successful carrier check', async ({ page }) => {
  const { dialog } = await installCommissioning(page, { noiseState: () => 'running',
    settings: { cos_source: 'hardware', cos_inverted: false } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const qualifier = dialog.getByRole('combobox', { name: 'Receiver squelch source' });
  const carrier = dialog.getByRole('button', { name: 'Check carrier detect' });
  await expect(qualifier).toBeEnabled();
  await carrier.click();
  await expect(carrier).toBeDisabled();
  await expect(qualifier).toBeDisabled();
  await expect(dialog.getByRole('button', { name: 'Check DSP squelch' })).toBeEnabled();
});

test('commissioning selects factory SHARI carrier polarity and uses the interface default PTT', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { noiseState: () => 'running',
    settings: { cos_source: 'hardware', cos_pin: 'gpio1', cos_inverted: false, ptt_pin: null } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByText(/Push-to-talk uses the interface default output/)).toBeVisible();
  await expect(dialog.getByRole('combobox', { name: 'Push-to-talk output', exact: true })).toHaveCount(0);
  await dialog.getByRole('combobox', { name: 'Receiver squelch source', exact: true })
    .selectOption({ label: 'SHARI / SA818 carrier detect' });
  await expect(dialog.getByRole('combobox', { name: 'Carrier detect input', exact: true })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  await expect.poll(() => writes.findLast(({ body }) => body?.settings)?.body.settings).toEqual({
    cos_source: 'hardware', cos_pin: null, cos_inverted: true,
  });
  await expect(dialog.getByRole('group', { name: 'Receiver status' })).toContainText('Active low (inverted)');
});

test('commissioning explains a refused PTT test and does not claim physical feedback', async ({ page }) => {
  let failure = 403;
  const { dialog } = await installCommissioning(page, { feedback: () => null, commissioningResponse: ({ body }) => {
    if (failure && body?.action === 'test') return { status: failure, json: {} };
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const testPtt = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await testPtt.click();
  await expect(dialog.getByRole('alert')).toContainText('The controller denied this request.');
  failure = 503;
  await testPtt.click();
  await expect(dialog.getByRole('alert')).toContainText('The controller could not start the transmit test.');
  failure = undefined;
  await testPtt.click();
  await expect(dialog.getByText('PTT is requested. Check the radio’s transmit indicator for actual keying.')).toBeVisible();
  await testPtt.click();
  await expect(dialog.getByText('PTT request ended. Check that the radio actually unkeyed.')).toBeVisible();
});

test('commissioning locks verified DSP and noise controls across Back', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, {
    settings: { squelch_level: 430, cos_source: 'dsp' }, clearMeasurementOnStop: true,
  });
  const receiver = dialog.getByRole('combobox', { name: 'Receiver squelch source', exact: true });
  const carrier = dialog.getByRole('button', { name: 'Check carrier detect', exact: true });
  const noise = dialog.getByRole('button', { name: 'Check receive noise again', exact: true });
  const dsp = dialog.getByRole('button', { name: 'Check DSP squelch', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByText('DSP squelch set and verified.')).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Test transmit', exact: true })).toBeEnabled();
  expect(writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind)).toEqual(['noise', 'squelch']);
  for (const field of [carrier, noise, dsp, receiver, dialog.getByLabel('Apply receive de-emphasis'),
    dialog.getByRole('slider', { name: /^Hardware capture gain/ })]) await expect(field).toBeDisabled();
  await expect(dialog.getByText('DSP squelch does not use hardware COS polarity.')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(dsp).toBeDisabled();
  await expect(carrier).toBeDisabled();
  await expect(noise).toBeDisabled();
  await expect(dialog.getByText('DSP squelch set and verified.')).toBeVisible();
});

test('commissioning verifies both receiver sources and defaults to DSP until hardware is selected', async ({ page }) => {
  let carrierState = 'running';
  const { dialog, writes } = await installCommissioning(page, { independentReceiverChecks: true,
    settings: { cos_source: 'hardware', cos_inverted: false, squelch_level: 430 },
    interfaces: () => [{ ...radio, capabilities: { ...radio.capabilities, external_ctcss: false } }],
    progress: kind => kind === 'cos' ? { state: carrierState, prompt: 'open_squelch' } : undefined });
  const source = dialog.getByRole('combobox', { name: 'Receiver squelch source', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const reads = () => writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind);
  await expect.poll(reads).toEqual(['noise', 'squelch', 'cos']);
  await expect(source).toHaveValue('dsp');
  await expect(source.getByRole('option', { name: 'External signaling', exact: true })).toHaveCount(0);
  await expect(source.getByRole('option', { name: 'Hardware carrier detect', exact: true })).toBeDisabled();
  carrierState = 'passed';
  await expect(source.getByRole('option', { name: 'Hardware carrier detect', exact: true })).toBeEnabled();
  await expect(source).toHaveValue('dsp');
  await source.selectOption('hardware');
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  const applied = dialog.getByRole('group', { name: 'Receiver status' });
  await expect(applied).toContainText('Hardware carrier detect');
  await expect(applied).toContainText('Active low (inverted)');
  expect(writes.find(({ body }) => body?.settings?.cos_source === 'hardware')?.body.settings)
    .toMatchObject({ cos_source: 'hardware', cos_inverted: true });
  await source.selectOption('dsp');
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  await expect(applied).toContainText('DSP squelch');
  await expect.poll(reads).toEqual(['noise', 'squelch', 'cos']);
});

test('commissioning retains port name focus while a lease keepalive is pending', async ({ page }) => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  let hold = false;
  const { dialog } = await installCommissioning(page, {
    leaseSeconds: 3,
    beforeKeepalive: () => {
      if (!hold) return;
      entered.resolve();
      return release.promise;
    },
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  await dialog.getByRole('button', { name: 'Back', exact: true }).click();
  const name = dialog.getByRole('textbox', { name: 'Port display name', exact: true });
  await name.fill('North');
  hold = true;
  try {
    await entered.promise;
    await expect(name).toBeEnabled();
    await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
    await page.keyboard.type(' repeater');
    await expect(name).toBeFocused();
    await expect(name).toHaveValue('North repeater');
  } finally {
    hold = false;
    release.resolve();
  }
});

test('commissioning keeps interface fields focused during polling and queues actions behind a delayed keepalive', async ({ page }) => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  let hold = false;
  let reads = 0;
  const { dialog, writes } = await installCommissioning(page, {
    leaseSeconds: 3,
    onSessionRead: () => { reads++; },
    beforeKeepalive: () => {
      if (!hold) return;
      entered.resolve();
      return release.promise;
    },
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const wiring = dialog.getByRole('combobox', { name: 'Transmit audio wiring', exact: true });
  await expect(wiring).toBeEnabled();
  await wiring.focus();
  const priorReads = reads;
  await expect.poll(() => reads).toBeGreaterThan(priorReads);
  await expect(wiring).toBeFocused();
  hold = true;
  try {
    await entered.promise;
    await expect(wiring).toBeEnabled();
    await expect(wiring).toBeFocused();
    await wiring.selectOption('b');
    const apply = dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true });
    await apply.focus();
    await page.keyboard.press('Space');
    expect(writes.some(({ body }) => body?.settings?.tone_output === 'b')).toBe(false);
  } finally {
    hold = false;
    release.resolve();
  }
  await expect.poll(() => writes.filter(({ body }) => body?.settings?.tone_output === 'b')).toHaveLength(1);
  await expect(wiring).toHaveValue('b');
});

test('commissioning keeps the transmit toggle focused until the test starts and after it stops', async ({ page }) => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  const { dialog, writes } = await installCommissioning(page, {
    beforeReference: () => {
      entered.resolve();
      return release.promise;
    },
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const transmit = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await expect(transmit).toBeEnabled();
  await transmit.focus();
  try {
    await page.keyboard.press('Space');
    await entered.promise;
    await expect(transmit).toHaveAttribute('aria-disabled', 'true');
    await expect(dialog.locator('[aria-busy="true"] .setup-action-prompt')).toHaveCount(0);
    await expect(transmit).toBeFocused();
    await page.keyboard.press('Space');
    expect(writes.filter(({ body }) => body?.action === 'test')).toHaveLength(1);
  } finally {
    release.resolve();
  }
  await expect(transmit).toHaveAttribute('aria-pressed', 'true');
  await page.keyboard.press('Space');
  await expect(transmit).toHaveAttribute('aria-pressed', 'false');
  await expect(transmit).toBeFocused();
  expect(writes.filter(({ body }) => body?.action === 'test').map(({ body }) => body.signal)).toEqual(['reference']);
});

test('rapidly activating the transmit toggle does not send another request before keying is acknowledged', async ({ page }) => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  const { dialog, writes } = await installCommissioning(page, { beforeReference: () => {
    entered.resolve();
    return release.promise;
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const transmitter = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await expect(transmitter).toBeEnabled();
  try {
    await transmitter.evaluate(button => {
      button.click();
      button.click();
    });
    await entered.promise;
    expect(writes.filter(({ body }) => body?.action === 'test')).toHaveLength(1);
  } finally {
    release.resolve();
  }
  await expect(transmitter).toHaveAttribute('aria-pressed', 'true');
  await transmitter.click();
  await expect(transmitter).toHaveAttribute('aria-pressed', 'false');
  expect(writes.filter(({ body }) => body?.action === 'test')).toHaveLength(1);
});

test('commissioning toggles the reference, updates gain while keyed, and gives stopping priority', async ({ page }) => {
  const acknowledgeGain = Promise.withResolvers();
  const { dialog, writes } = await installCommissioning(page, { noiseState: () => 'needs_verification',
    beforeTransmitGain: ({ tx_a_gain: level }) => level === 503 ? acknowledgeGain.promise : undefined,
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const transmit = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  const gain = dialog.getByRole('slider', { name: 'Output A gain', exact: true });
  await expect(transmit).toHaveAttribute('aria-pressed', 'false');
  await expect(dialog.getByRole('button', { name: 'Test push-to-talk', exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Stop test', exact: true })).toHaveCount(0);
  await transmit.click();
  await expect(transmit).toHaveAttribute('aria-pressed', 'true');
  for (const nextGain of [501, 502]) {
    await expect(gain).toBeEnabled();
    await gain.press('ArrowRight');
    await expect(gain).toHaveValue(String(nextGain));
    await expect.poll(() => writes.filter(({ body }) => body?.settings?.tx_a_gain != null).at(-1)?.body.settings)
      .toEqual({ tx_a_gain: nextGain });
    await expect(transmit).toHaveAttribute('aria-pressed', 'true');
  }
  expect(writes.filter(({ body }) => body?.action === 'test').map(({ body }) => body.signal)).toEqual(['reference']);
  await expect.poll(() => writes.some(({ body }) => body?.action === 'keepalive')).toBe(true);
  await expect(transmit).toHaveAttribute('aria-pressed', 'true');
  try {
    await gain.press('ArrowRight');
    await expect.poll(() => writes.some(({ body }) => body?.settings?.tx_a_gain === 503)).toBe(true);
    await expect(gain).toBeEnabled();
    await gain.press('ArrowRight');
    await expect(gain).toHaveValue('504');
    await expect(transmit).toBeEnabled();
    await transmit.click();
    expect(writes.filter(({ body }) => body?.action === 'stop')).toHaveLength(0);
  } finally {
    acknowledgeGain.resolve();
  }

  await expect(transmit).toHaveAttribute('aria-pressed', 'false');
  expect(writes.filter(({ body }) => body?.action === 'stop')).toHaveLength(1);
  expect(writes.filter(({ body }) => body?.settings?.tx_a_gain != null)
    .map(({ body }) => body.settings.tx_a_gain)).toEqual([501, 502, 503]);
});

test('commissioning runs carrier detect after filtered noise makes DSP squelch unsuitable', async ({ page }) => {
  let squelch = 'running';
  let cos = 'running';
  const { dialog, writes } = await installCommissioning(page, { settings: { squelch_level: 430 }, progress: kind => {
    if (kind === 'squelch') return { state: squelch, prompt: 'key_radio' };
    if (kind === 'cos') return { state: cos, prompt: 'open_squelch' };
  } });
  const probes = () => writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind);
  const transmit = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect.poll(probes).toEqual(['noise', 'squelch']);
  await expect(transmit).toHaveCount(0);
  squelch = 'not_applicable';
  await expect.poll(probes).toEqual(['noise', 'squelch', 'cos']);
  await expect(transmit).toHaveCount(0);
  cos = 'passed';
  await expect(transmit).toBeEnabled();
  expect(writes.some(({ body }) => body?.action === 'test')).toBe(false);
});

test('commissioning checks hardware carrier and leaves a manual DSP check after inconclusive noise', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { noiseState: () => 'needs_verification',
    progress: kind => kind === 'cos' ? { state: 'needs_verification' } : undefined });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByText('Needs verification', { exact: true })).toBeVisible();
  const probes = () => writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind);
  await expect.poll(probes).toEqual(['noise', 'cos']);
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await expect(next).toBeEnabled();
  await dialog.getByRole('button', { name: 'Check receive noise again', exact: true }).click();
  await expect.poll(probes).toEqual(['noise', 'cos', 'noise', 'cos']);
  await expect(next).toBeEnabled();
  await dialog.getByRole('button', { name: 'Check DSP squelch', exact: true }).click();
  await expect(dialog.getByLabel('Apply receive de-emphasis')).toBeChecked();
  expect(probes()).toEqual(['noise', 'cos', 'noise', 'cos', 'squelch']);
});

test('commissioning does not replace a manually selected carrier source after automatic noise', async ({ page }) => {
  let noise = 'running';
  const { dialog, writes } = await installCommissioning(page, { noiseState: () => noise });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByText('Measurement in progress.', { exact: true })).toBeVisible();
  const source = dialog.getByRole('combobox', { name: 'Receiver squelch source', exact: true });
  await source.selectOption('hardware');
  await dialog.getByRole('button', { name: 'Apply interface adjustments', exact: true }).click();
  noise = 'passed';
  await expect(dialog.getByText('Verified', { exact: true })).toBeVisible();
  await expect(source).toHaveValue('hardware');
  expect(writes.some(({ body }) => body?.kind === 'squelch')).toBe(false);
});

for (const [name, unsupported, measure] of [['hardware carrier', 'dsp_squelch', 'cos'], ['DSP squelch', 'cos', 'squelch']]) {
  test(`commissioning runs ${name} on an interface that reports only that receiver qualifier`, async ({ page }) => {
    const { dialog, writes } = await installCommissioning(page, {
      interfaces: () => [{ ...radio, capabilities: { ...radio.capabilities, [unsupported]: false } }],
    });
    await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
    await expect(dialog.getByRole('button', { name: 'Test transmit', exact: true })).toBeEnabled();
    const unavailable = measure === 'cos' ? 'DSP squelch' : 'Hardware carrier detect';
    await expect(dialog.getByRole('combobox', { name: 'Receiver squelch source' })
      .getByRole('option', { name: unavailable, exact: true })).toHaveCount(0);
    expect(writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind)).toEqual(['noise', measure]);
    expect(writes.some(({ body }) => body?.action === 'test')).toBe(false);
  });
}

test('commissioning sends shared voice and signaling to Output B before a reference test', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { settings: { tx_a_gain: 425, tx_b_gain: 540 } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const wiring = dialog.getByRole('combobox', { name: 'Transmit audio wiring', exact: true });
  await expect(wiring).toHaveValue('shared');
  await wiring.selectOption({ label: 'Shared voice and signaling on Output B' });
  await expect(dialog.getByRole('slider', { name: /^Output B gain/ })).toHaveValue('540');
  await expect(dialog.getByRole('slider', { name: /^Output A gain/ })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Test transmit', exact: true }).click();
  await expect.poll(() => writes.some(({ body }) => body?.signal === 'reference')).toBe(true);
  const staged = writes.findIndex(({ body }) => body?.settings?.tone_output === 'shared_b');
  expect(staged).toBeGreaterThan(-1);
  expect(writes.findIndex(({ body }) => body?.signal === 'reference')).toBeGreaterThan(staged);
  await expect(wiring).toHaveValue('shared_b');
});

test('commissioning stages separate tone wiring and tests the other voice output', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const wiring = dialog.getByRole('combobox', { name: 'Transmit audio wiring', exact: true });
  await expect(wiring).toHaveValue('shared');
  await expect(dialog.getByText(/adjust the selected output gain until a service monitor reads 3 kHz deviation/)).toBeVisible();
  await wiring.selectOption('a');
  await expect(dialog.getByRole('slider', { name: /^Output B gain/ })).toBeVisible();
  await expect(dialog.getByRole('slider', { name: /^Output A gain/ })).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Test transmit', exact: true }).click();
  await expect.poll(() => writes.some(({ body }) => body?.signal === 'reference')).toBe(true);
  expect(writes.findIndex(({ body }) => body?.settings?.tone_output === 'a')).toBeGreaterThan(-1);
  expect(writes.findIndex(({ body }) => body?.signal === 'reference'))
    .toBeGreaterThan(writes.findIndex(({ body }) => body?.settings?.tone_output === 'a'));
});

test('commissioning explains DTMF retries and preserves verified voice calibration', async ({ page }) => {
  let clipped = false;
  let probe = { state: 'needs_verification', received: [] };
  const { dialog, writes } = await installCommissioning(page, {
    progress: kind => kind === 'dtmf' ? probe : undefined,
    dtmfObservations: () => ({ adc_clipped: clipped }),
  });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await next.click();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeFocused();
  await dialog.getByRole('button', { name: 'Start check', exact: true }).click();
  await expect(dialog.getByText('Verified', { exact: true })).toBeVisible();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'DTMF calibration', exact: true })).toBeFocused();
  await dialog.getByRole('button', { name: 'Start check', exact: true }).click();
  await expect(dialog.getByText(/No keys decoded/)).toBeVisible();
  probe = { state: 'needs_verification', received: ['1', 'A'] };
  await expect(dialog.getByText(/Decoded keys.*1 A/)).toBeVisible();
  await expect(dialog.getByText(/recording did not verify all four tones/)).toBeVisible();
  clipped = true;
  await expect(dialog.getByText(/Receive audio is clipping/)).toBeVisible();
  clipped = false;
  probe = { state: 'passed', received: ['1', 'A', 'D', '*'] };
  await expect(dialog.getByText(/recording did not verify all four tones/)).toHaveCount(0);
  await expect(dialog.getByText(/Decoded keys.*1 A D \*/)).toBeVisible();
  await next.click();
  await expect(dialog.getByRole('listitem').filter({ hasText: 'Voice calibration' })).toContainText('Verified');
  expect(writes.filter(({ body }) => body?.action === 'measure' && body?.kind === 'dtmf')).toHaveLength(1);
});

test('commissioning calibrates independent CTCSS and recovers the exact saved port before activation', async ({ page }) => {
  let active = false;
  let ctcss = { state: 'needs_verification', prompt: 'unkey_radio' };
  let decoderPeak = 0;
  const { dialog, writes } = await installCommissioning(page, { malformedSave: true, isActive: () => active,
    ctcssPeak: () => decoderPeak, portIdentity: null, progress: kind => kind === 'ctcss' ? ctcss : undefined });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByLabel('Callsign', { exact: true }).fill('N0CALL/R');
  await expect(dialog.getByLabel('Port display name', { exact: true })).toHaveValue('N0CALL/R');
  await dialog.getByLabel('Port display name', { exact: true }).fill('North repeater');
  await next.click();
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByLabel('Apply receive de-emphasis')).toBeChecked();
  await dialog.getByRole('combobox', { name: 'Transmit audio wiring', exact: true }).selectOption('b');
  await expect(dialog.getByRole('slider', { name: /^Output A gain/ })).toBeVisible();
  await expect(dialog.getByRole('slider', { name: /^Output B gain/ })).toHaveCount(0);
  await next.click();
  const squelch = dialog.getByRole('combobox', { name: 'Squelch type', exact: true });
  await expect(squelch.getByRole('option')).toHaveText(['Carrier', 'CTCSS', 'DCS']);
  await expect(squelch).toHaveValue('none');
  await squelch.selectOption('ctcss');
  await dialog.getByLabel('Require signaling on receive').check();
  await squelch.selectOption('none');
  await squelch.selectOption('ctcss');
  await expect(dialog.getByLabel('Require signaling on receive')).not.toBeChecked();
  const receive = dialog.getByRole('group', { name: 'Receive signaling', exact: true });
  const transmit = dialog.getByRole('group', { name: 'Transmit signaling', exact: true });
  await receive.getByLabel('Require signaling on receive').check();
  await transmit.getByLabel('Send signaling on transmit').check();
  await receive.getByRole('combobox', { name: 'CTCSS frequency (Hz)', exact: true }).selectOption('100');
  await transmit.getByRole('combobox', { name: 'CTCSS frequency (Hz)', exact: true }).selectOption('123');
  await expect(receive.getByLabel('Receive CTCSS source')).toHaveValue('dsp');
  await next.click();
  const check = dialog.getByRole('button', { name: 'Start check', exact: true });
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeFocused();
  await check.click();
  await expect(dialog.locator('dd').filter({ hasText: /-23.*LUFS/ })).toBeVisible();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'DTMF calibration', exact: true })).toBeFocused();
  await check.click();
  await expect(dialog.getByText(/Decoded keys.*1 A D \*/)).toBeVisible();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive CTCSS calibration' })).toBeFocused();
  const meter = dialog.locator('.setup-observations > div').filter({ hasText: 'CTCSS decoder peak' }).locator('dd');
  await expect(meter).toHaveText('Unavailable');
  await expect(dialog.getByText(/Aim for a decoder peak of −22\.7 dBFS/)).toBeVisible();
  await check.click();
  await expect(dialog.getByText('Release the test radio’s push-to-talk now.', { exact: true })).toBeVisible();
  await expect(meter).toContainText(/[-−]∞\u2069? dBFS/);
  decoderPeak = 2400;
  await expect(meter).toContainText(/[-−]22\.7\u2069? dBFS/);
  await expect(dialog.getByText(/PCM codes/)).toHaveCount(0);
  ctcss = { state: 'passed', prompt: null };
  await expect(dialog.getByText('Verified', { exact: true })).toBeVisible();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Set transmit signaling level' })).toBeFocused();
  const ctcssGuidance = dialog.getByText(/3\.6 kHz combined peak deviation/);
  await expect(ctcssGuidance).toContainText('1 kHz reference at −10.5 dBFS peak');
  await expect(ctcssGuidance).toContainText('3.0 kHz reference plus 0.6 kHz CTCSS');
  await expect(ctcssGuidance).toContainText('reliably decodes CTCSS over several key-ups');
  await expect(dialog.getByRole('slider', { name: /^Encoder output level/ })).toHaveValue('-24.5');
  await expect(dialog.getByRole('slider', { name: /^Output B gain/ })).toBeVisible();
  await expect(dialog.getByRole('slider', { name: /^Output A gain/ })).toHaveCount(0);
  await expect(dialog.getByRole('spinbutton')).toHaveCount(0);
  await expect(dialog.getByRole('button', { name: 'Apply levels', exact: true })).toHaveCount(0);
  const signaling = dialog.getByRole('button', { name: 'Test transmit signaling', exact: true });
  await expect(signaling).toHaveAttribute('aria-pressed', 'false');
  await signaling.click();
  await expect(signaling).toHaveAttribute('aria-pressed', 'true');
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Review and save the port' })).toBeFocused();
  await expect(dialog.getByRole('heading', { name: 'Review and save the port' })).toHaveAccessibleDescription(/Step.*8.*of.*8/);
  const summary = dialog.getByRole('region', { name: 'Port settings to save' });
  await expect(summary).toContainText('N0CALL/R');
  await expect(summary).toContainText('North repeater');
  await expect(summary).toContainText('USB radio interface');
  await expect(summary).toContainText('Simplex');
  await expect(summary).toContainText(/100.*Hz/);
  await expect(summary).toContainText(/123.*Hz/);
  await expect(dialog.getByRole('listitem').filter({ hasText: /Receiver noise.*Verified/ })).toBeVisible();
  await expect(dialog.getByRole('listitem').filter({ hasText: /DSP squelch.*Verified/ })).toBeVisible();
  await expect(dialog.getByRole('listitem').filter({ hasText: 'Hardware carrier detect' })).toHaveCount(0);
  await expect(dialog.getByRole('listitem').filter({ hasText: /Receive CTCSS calibration.*Verified/ })).toBeVisible();
  await expect(dialog.getByRole('listitem').filter({ hasText: /Transmit signaling test.*Run/ })).toBeVisible();
  await expect(dialog.getByRole('button', { name: /verify|start check|stop test/i })).toHaveCount(0);
  await expect(dialog.getByRole('slider')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Save port', exact: true }).click();
  await expect(dialog.getByText('Activation pending.', { exact: true })).toBeVisible();
  await expect(dialog.getByRole('button', { name: 'Save port', exact: true })).toHaveCount(0);
  active = true;
  await expect(dialog.getByText('Port settings are active.', { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
  expect(writes.find(({ body }) => body?.settings?.callsign)?.body.settings).toMatchObject({ callsign: 'N0CALL/R', name: 'North repeater' });
  expect(writes.find(({ body }) => body?.settings?.rx_ctcss_hz)?.body.settings).toMatchObject({
    rx_ctcss_hz: 100, tx_ctcss_hz: 123, rx_ctcss_source: 'dsp',
  });
  expect(writes.some(({ body }) => body?.settings?.tx_signaling_level_dbfs != null)).toBe(false);
});

for (const output of ['shared', 'shared_b']) {
  test('commissioning preserves CTCSS level and explains the preview limit on ' + output, async ({ page }) => {
    const { dialog, writes } = await installCommissioning(page, { settings: { tone_output: output, tx_signaling_level_dbfs: -2 } });
    const next = dialog.getByRole('button', { name: 'Next', exact: true });
    await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
    await next.click();
    await dialog.getByRole('combobox', { name: 'Squelch type', exact: true }).selectOption('ctcss');
    const transmit = dialog.getByRole('group', { name: 'Transmit signaling', exact: true });
    await transmit.getByRole('checkbox', { name: 'Send signaling on transmit' }).check();
    await transmit.getByRole('combobox', { name: 'CTCSS frequency (Hz)', exact: true }).selectOption('100');
    await next.click();
    await next.click();
    await next.click();
    await expect(dialog.getByRole('heading', { name: 'Set transmit signaling level' })).toBeFocused();
    const encoder = dialog.getByRole('slider', { name: /^Encoder output level/ });
    await expect(dialog.getByRole('slider', { name: /^Output [AB] gain/ })).toHaveCount(0);
    const limit = dialog.getByRole('status').filter({ hasText: 'limits the CTCSS tone to −3.1 dBFS' });
    const signaling = dialog.getByRole('button', { name: 'Test transmit signaling', exact: true });
    await expect(encoder).toHaveValue('-2');
    await expect(limit).toHaveCount(0);
    await signaling.click();
    await expect(limit).toBeVisible();
    await expect(encoder).toHaveValue('-2');
    await signaling.click();
    await expect(limit).toHaveCount(0);
    expect(writes.some(({ body }) => body?.settings?.tx_signaling_level_dbfs != null)).toBe(false);
  });
}

test('commissioning stays on the current screen until physical PTT is released', async ({ page }) => {
  let held = true;
  const { dialog, writes } = await installCommissioning(page, { refuseStop: () => held });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await dialog.getByRole('button', { name: 'Test transmit', exact: true }).click();
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByText(/controller has not confirmed that PTT released/i)).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'Configure the port', exact: true })).toHaveCount(0);
  held = false;
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await expect(dialog.getByRole('heading', { name: 'Configure the port', exact: true })).toBeFocused();
  await dialog.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(writes.at(-1).method).toBe('DELETE');
});

test('commissioning distinguishes a manual device selection from the discovered interface', async ({ page }) => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  const { dialog, writes } = await installCommissioning(page, { beforeMeasure: kind => {
    if (kind !== 'noise') return;
    entered.resolve();
    return release.promise;
  } });
  await dialog.getByRole('button', { name: 'Choose a device manually' }).click();
  const backend = dialog.getByRole('combobox', { name: 'Interface type', exact: true });
  await backend.selectOption('usb');
  await backend.selectOption('alsa');
  await dialog.getByLabel('Controller device identifier', { exact: true }).fill('hw:1,0');
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByText(/Active interface.*hw:1,0/)).toBeVisible();
  await expect(dialog.getByRole('combobox', { name: 'Radio interface', exact: true })).toHaveValue('');
  await entered.promise;
  try {
    const change = dialog.getByRole('button', { name: 'Change interface', exact: true });
    await expect(change).toBeEnabled();
    await change.click();
    expect(writes.some(({ method }) => method === 'DELETE')).toBe(false);
  } finally {
    release.resolve();
  }
  await expect(dialog.getByRole('group', { name: 'Manual device selection' })).toBeVisible();
  expect(writes[0]).toEqual({ method: 'POST', body: { manual: { backend: 'alsa', device_identifier: 'hw:1,0' } } });
  expect(writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind)).toEqual(['noise']);
  expect(writes.some(({ method }) => method === 'DELETE')).toBe(true);
});

test('commissioning rescans a missing interface and preserves a still-connected selection', async ({ page }) => {
  let devices = [];
  const { dialog, writes } = await installCommissioning(page, { interfaces: () => devices });
  const rescan = dialog.getByRole('button', { name: 'Check again', exact: true });
  const selector = dialog.getByRole('combobox', { name: 'Radio interface', exact: true });
  expect(writes).toEqual([]);
  await expect(selector).toHaveCount(0);
  devices = [radio];
  await rescan.click();
  await expect(selector).toHaveValue(radio.id);
  const added = { ...radio, id: 'usb2', label: 'Spare interface' };
  devices = [added, radio];
  await rescan.click();
  await expect(selector.getByRole('option', { name: added.label })).toHaveCount(1);
  await expect(selector).toHaveValue(radio.id);
  devices = [added];
  await rescan.click();
  await expect(selector).toHaveValue(added.id);
  expect(writes).toEqual([]);
});

test('commissioning releases using one renewed validator and treats an already retired lease as closed', async ({ page }) => {
  let deleted = 0;
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ method }) => {
    if (method === 'DELETE') return { status: ++deleted <= 3 ? 412 : 410, json: {} };
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  const close = dialog.getByRole('button', { name: 'Close', exact: true });
  await close.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  expect(deleted).toBe(2);
  await close.click();
  await expect(dialog).toHaveCount(0);
  expect(writes.filter(({ method }) => method === 'DELETE')).toHaveLength(4);
  expect(writes.some(({ body }) => body?.action === 'save')).toBe(false);
});

test('commissioning can still close explicitly after a tab cleanup request fails', async ({ page }) => {
  let closeStatus = 503;
  const { dialog, writes } = await installCommissioning(page, { leaseSeconds: 0,
    commissioningResponse: ({ method }) => {
      if (method === 'DELETE' && closeStatus) return { status: closeStatus, json: {} };
    } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  const deletions = () => writes.filter(({ method }) => method === 'DELETE');
  await page.evaluate(() => globalThis.dispatchEvent(new Event('pagehide')));
  await expect.poll(() => deletions().length).toBe(1);
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  closeStatus = undefined;
  await dialog.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(deletions()).toHaveLength(2);
  expect(writes.some(({ body }) => body?.action === 'keepalive')).toBe(false);
});

test('commissioning returns to interface selection when the controller retires its lease', async ({ page }) => {
  let readStatus;
  const { dialog, writes } = await installCommissioning(page, {
    settings: { rx_tone_family: 'ctcss', tx_tone_family: 'none', rx_ctcss_hz: 100, rx_ctcss_source: 'dsp' },
    commissioningResponse: ({ method, path }) => {
      if (readStatus && method === 'GET' && path === session) return { status: readStatus, json: {} };
    },
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Receive CTCSS calibration']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  readStatus = 500;
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'Receive CTCSS calibration' })).toBeVisible();
  readStatus = 410;
  await expect(dialog.getByRole('heading', { name: 'Choose and test a radio interface' })).toBeFocused();
  await expect(dialog.getByRole('button', { name: 'Test interface', exact: true })).toBeEnabled();
  await expect(next).toBeDisabled();
  expect(writes.some(({ body }) => body?.action === 'save')).toBe(false);
});

test('commissioning checks the provisional session link before beginning hardware commands', async ({ page }) => {
  let acquisitions = 0;
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ method, path, state }) => {
    if (method !== 'POST' || path !== commissioning) return;
    acquisitions++;
    if (acquisitions === 1) return { status: 201, json: {} };
    if (acquisitions === 2) return { status: 201, json: { _links: { self: link(commissioning) } } };
    return { status: 201, json: state };
  } });
  const acquire = dialog.getByRole('button', { name: 'Test interface', exact: true });
  for (const count of [1, 2]) {
    await acquire.click();
    await expect(dialog.getByRole('alert')).toBeVisible();
    await expect(acquire).toBeEnabled();
    expect(writes).toHaveLength(count);
  }
  await acquire.click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  expect(writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind)).toEqual(['noise', 'squelch']);
});

test('commissioning releases the previous provisional session before retrying a failed opening read', async ({ page }) => {
  let failRead = true;
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ method, path }) => {
    if (failRead && method === 'GET' && path === session) {
      failRead = false;
      return { status: 500, json: {} };
    }
  } });
  const acquire = dialog.getByRole('button', { name: 'Test interface', exact: true });
  await acquire.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await acquire.click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  expect(writes.slice(0, 3).map(({ method, body }) => [method, body])).toEqual([
    ['POST', { interface_id: radio.id }], ['DELETE', null], ['POST', { interface_id: radio.id }],
  ]);
});

test('leaving saved-port settings releases a test session returned after navigation', async ({ page }) => {
  const started = Promise.withResolvers();
  const release = Promise.withResolvers();
  const { writes } = await installCommissioning(page, {
    existing: { name: 'Saved duplex radio', callsign: 'N0FIX', radio: { duplex_mode: 'full' } },
    commissioningResponse: async ({ method, path, state }) => {
      if (method !== 'POST' || path !== commissioning) return;
      started.resolve();
      await release.promise;
      return { status: 201, headers: { Location: session }, json: state };
    },
  });
  await openPortConfiguration(page, 'Saved duplex radio');
  const panel = await selectPortSetting(page, 'Port Setup Wizard');
  await expect(panel.getByRole('combobox', { name: 'Radio operation' })).toHaveValue('repeater');
  await panel.getByRole('button', { name: 'Next', exact: true }).click();
  await panel.getByRole('button', { name: 'Test current interface', exact: true }).click();
  try {
    await started.promise;
    await panel.locator('.port-settings-header').getByRole('button', { name: 'Back', exact: true }).click();
    await expect(page.getByRole('banner').getByRole('heading', { level: 1 })).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect.poll(() => writes.map(({ method, body }) => [method, body])).toEqual([
    ['POST', { existing_port: portId }], ['DELETE', null],
  ]);
});

test('legacy saved-port setup uses the authored name and asks for a missing callsign before testing', async ({ page }) => {
  const { writes } = await installCommissioning(page, { existing: { name: 'Legacy station', authoredOnly: true },
    interfaces: () => undefined });
  await openPortConfiguration(page, 'Legacy station');
  const panel = await selectPortSetting(page, 'Port Setup Wizard');
  const callsign = panel.getByRole('textbox', { name: 'Callsign', exact: true });
  await expect(callsign).toHaveValue('');
  await expect(panel.getByRole('textbox', { name: 'Port display name' })).toHaveValue('Legacy station');
  await expect(panel.getByRole('combobox', { name: 'Radio operation' })).toHaveValue('simplex');
  const next = panel.getByRole('button', { name: 'Next', exact: true });
  await next.click();
  await expect(callsign).toBeFocused();
  await callsign.fill('N0LEG');
  await next.click();
  await expect(panel.getByRole('button', { name: 'Test current interface' })).toBeEnabled();
  expect(writes).toEqual([]);
});

test('saved-port setup asks for a missing effective display name before testing', async ({ page }) => {
  const { writes } = await installCommissioning(page, { existing: { name: 'Repeater', callsign: 'N0FIX',
    effective: { callsign: 'N0FIX' } } });
  await openPortConfiguration(page, 'Repeater');
  const panel = await selectPortSetting(page, 'Port Setup Wizard');
  await expect(panel.getByRole('textbox', { name: 'Callsign', exact: true })).toHaveValue('N0FIX');
  const name = panel.getByRole('textbox', { name: 'Port display name', exact: true });
  await expect(name).toHaveValue('');
  const next = panel.getByRole('button', { name: 'Next', exact: true });
  await next.click();
  await expect(name).toBeFocused();
  await name.fill('North repeater');
  await next.click();
  await expect(panel.getByRole('button', { name: 'Test current interface' })).toBeEnabled();
  expect(writes).toEqual([]);
});

for (const status of [200, 500]) {
  test(`leaving saved-port setup cancels a queued adjustment after keepalive status ${status}`, async ({ page }) => {
    const entered = Promise.withResolvers();
    const release = Promise.withResolvers();
    let hold = false;
    const { writes } = await installCommissioning(page, {
      existing: { name: 'Saved radio', callsign: 'N0FIX', radio: { duplex_mode: 'half' } },
      leaseSeconds: 3, settings: { tx_preemphasis: false },
      commissioningResponse: async ({ body, state }) => {
        if (!hold || body?.action !== 'keepalive') return;
        hold = false;
        const previous = structuredClone(state);
        entered.resolve();
        await release.promise;
        return { status, headers: { ETag: '"late-keepalive"' }, json: status === 200 ? previous : {} };
      },
    });
    await openPortConfiguration(page, 'Saved radio');
    const panel = await selectPortSetting(page, 'Port Setup Wizard');
    const next = panel.getByRole('button', { name: 'Next', exact: true });
    await next.click();
    await panel.getByRole('button', { name: 'Test current interface' }).click();
    await expect(next).toBeEnabled();
    hold = true;
    let late;
    try {
      await entered.promise;
      late = page.waitForResponse(response => response.headers().etag === '"late-keepalive"');
      await panel.getByRole('checkbox', { name: 'Apply transmit pre-emphasis' }).check();
      await panel.getByRole('button', { name: 'Apply interface adjustments' }).click();
      await panel.locator('.port-settings-header').getByRole('button', { name: 'Back', exact: true }).click();
      await expect(page.getByRole('banner').getByRole('heading', { level: 1 })).toBeVisible();
    } finally {
      release.resolve();
    }
    await late;
    await expect.poll(() => writes.filter(({ method }) => method === 'DELETE')).toHaveLength(1);
    expect(writes.some(({ body }) => body?.settings?.tx_preemphasis === true)).toBe(false);
  });
}

for (const status of [200, 500]) {
  test(`commissioning ignores an older in-flight meter response with status ${status} after an adjustment`, async ({ page }) => {
    const reading = Promise.withResolvers();
    const release = Promise.withResolvers();
    let hold = false;
    const { dialog, writes } = await installCommissioning(page, { settings: { tx_preemphasis: false },
      commissioningResponse: async ({ method, path, state }) => {
        if (!hold || method !== 'GET' || path !== session) return;
        hold = false;
        const old = structuredClone(state);
        reading.resolve();
        await release.promise;
        return { status, headers: { ETag: '"prior-meter-revision"' }, json: status === 200 ? old : {} };
      } });
    await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
    await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
    const control = dialog.getByRole('checkbox', { name: 'Apply transmit pre-emphasis' });
    const apply = dialog.getByRole('button', { name: 'Apply interface adjustments' });
    hold = true;
    const delayedResponse = page.waitForResponse(response => response.headers().etag === '"prior-meter-revision"');
    try {
      await reading.promise;
      await control.check();
      await apply.click();
      await expect.poll(() => writes.some(({ body }) => body?.settings?.tx_preemphasis === true)).toBe(true);
      await expect(apply).toBeEnabled();
    } finally {
      release.resolve();
    }
    await delayedResponse;
    await expect(control).toBeChecked();
    await expect(dialog.getByRole('alert')).toHaveCount(0);
  });
}

test('commissioning stops an active or a newly acknowledged transmit test when its tab is hidden', async ({ page }) => {
  const entered = Promise.withResolvers();
  const release = Promise.withResolvers();
  let tests = 0;
  const { dialog, writes } = await installCommissioning(page, { beforeReference: () => {
    if (++tests < 2) return;
    entered.resolve();
    return release.promise;
  } });
  const visibility = hidden => page.evaluate(value => {
    Object.defineProperty(document, 'hidden', { configurable: true, value });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const transmit = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await transmit.click();
  await expect(transmit).toHaveAttribute('aria-pressed', 'true');
  await visibility(true);
  await expect(transmit).toHaveAttribute('aria-pressed', 'false');
  await visibility(false);
  await transmit.click();
  try {
    await entered.promise;
    await visibility(true);
  } finally {
    release.resolve();
  }
  await expect(transmit).toBeEnabled();
  await expect.poll(() => writes.filter(({ body }) => ['test', 'stop'].includes(body?.action)).map(({ body }) => body.action))
    .toEqual(['test', 'stop', 'test', 'stop']);
  await expect(transmit).toHaveAttribute('aria-pressed', 'false');
});

test('commissioning refreshes a stale session validator without replaying the rejected adjustment', async ({ page }) => {
  let reject = true;
  const { dialog, writes } = await installCommissioning(page, { settings: { tx_preemphasis: false },
    commissioningResponse: ({ body }) => {
      if (reject && body?.settings?.tx_preemphasis === true) return { status: 412, json: {} };
    } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  const preemphasis = dialog.getByRole('checkbox', { name: 'Apply transmit pre-emphasis' });
  await preemphasis.check();
  const apply = dialog.getByRole('button', { name: 'Apply interface adjustments' });
  await apply.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(preemphasis).toBeChecked();
  const edits = () => writes.filter(({ body }) => body?.settings?.tx_preemphasis === true);
  expect(edits()).toHaveLength(1);
  reject = false;
  await apply.click();
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  await expect.poll(() => edits().length).toBe(2);
});

test('commissioning offers full-keypad verification with the complete DTMF prompt', async ({ page }) => {
  let keypad = { state: 'running', prompt: 'send_digits' };
  let updatedDecoder = false;
  const { dialog, writes } = await installCommissioning(page, { progress: kind => kind === 'dtmf_full' ? keypad : undefined,
    commissioningResponse: ({ method, path, state }) => {
      if (updatedDecoder && method === 'GET' && path === session && state.result?.kind === 'dtmf_full') {
        state.result = { kind: 'dtmf', state: 'passed' };
      }
    } });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  await dialog.getByRole('button', { name: 'Start check', exact: true }).click();
  await expect(dialog.getByText('Verified', { exact: true })).toBeVisible();
  const keypadCheck = dialog.getByRole('button', { name: 'Verify full keypad', exact: true });
  await keypadCheck.click();
  await expect(dialog.getByRole('status').filter({ hasText: 'Send every key on the keypad with a pause between keys.' })).toBeVisible();
  keypad = { state: 'needs_verification', prompt: null, received: ['1', '2'] };
  await expect(dialog.getByText(/Decoded keys.*1 2/)).toBeVisible();
  await expect(dialog.getByText(/did not verify all four tones/)).toHaveCount(0);
  keypad = { state: 'passed', prompt: null, received: ['1', '2', '3', 'A', '4', '5', '6', 'B', '7', '8', '9', 'C', '*', '0', '#', 'D'] };
  await expect(keypadCheck).toBeDisabled();
  await expect(dialog.getByText(/Decoded keys.*7 8 9 C \* 0 # D/)).toBeVisible();
  updatedDecoder = true;
  await expect(keypadCheck).toBeDisabled();
  await next.click();
  await expect(dialog.getByRole('listitem').filter({ hasText: 'DTMF decoder' })).toContainText('Verified');
  expect(writes.filter(({ body }) => body?.kind === 'dtmf_full')).toHaveLength(1);
});

test('commissioning reads an uncertain save until the exact receipt arrives without another write', async ({ page }) => {
  let published = false;
  const exactReceipt = { created: portId, desired_revision: 'test-2', _links: { self: link(port), 'rpt:changes': link(changes) } };
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ body, method, path, state }) => {
    if (body?.action === 'save') {
      state.save_state = 'uncertain';
      return { status: 202, json: {} };
    }
    if (published && method === 'GET' && path === session && state.save_state === 'uncertain') {
      state.save_state = 'saved';
      state.saved = exactReceipt;
    }
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Review and save the port']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  const save = dialog.getByRole('button', { name: 'Save port', exact: true });
  await save.click();
  const check = dialog.getByRole('button', { name: 'Read saved settings', exact: true });
  await expect(check).toBeEnabled();
  await expect(save).toHaveCount(0);
  await check.click();
  await expect(check).toBeEnabled();
  published = true;
  await check.click();
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
});

test('commissioning never resubmits an uncertain save after its session expires', async ({ page }) => {
  let expired = false;
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ method, path, body, state }) => {
    if (body?.action === 'save') {
      state.save_state = 'uncertain';
      return { status: 503, json: {} };
    }
    if (expired && method === 'GET' && path === session) return { status: 410, json: {} };
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Review and save the port']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  const save = dialog.getByRole('button', { name: 'Save port', exact: true });
  await save.click();
  const check = dialog.getByRole('button', { name: 'Read saved settings', exact: true });
  await expect(check).toBeEnabled();
  expired = true;
  await expect(dialog.getByRole('alert')).toBeVisible();
  await check.click();
  await expect(check).toBeEnabled();
  await expect(save).toHaveCount(0);
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
});

test('closing a wizard with a delayed save receipt leaves the saved port intact', async ({ page }) => {
  await page.clock.install();
  let published = false;
  let savedReads = 0;
  const saved = { created: portId, desired_revision: 'test-2', _links: { self: link(port) } };
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ body, method, path, state }) => {
    if (body?.action === 'save') {
      state.save_state = 'uncertain';
      return { status: 503, json: {} };
    }
    if (published && method === 'GET' && path === session) {
      state.save_state = 'saved';
      state.saved = saved;
      savedReads++;
    }
  } });
  // Pause before acquisition so the close read, rather than the meter poll, sees the saved receipt.
  await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Review and save the port']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  await dialog.getByRole('button', { name: 'Save port', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Read saved settings', exact: true })).toBeEnabled();
  published = true;
  await dialog.getByRole('button', { name: 'Close', exact: true }).click();
  await expect(dialog).toHaveCount(0);
  expect(savedReads).toBe(1);
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
  expect(writes.some(({ method }) => method === 'DELETE')).toBe(false);
});

test('commissioning keeps the wizard editable after a definitive port save rejection', async ({ page }) => {
  let writesReceived = 0;
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ body, state }) => {
    if (body?.action !== 'save') return;
    writesReceived++;
    if (writesReceived === 1) return { status: 422, json: { error: 'invalid_request' } };
    if (writesReceived === 2) return { status: 202, json: { created: portId } };
    const saved = { created: portId, desired_revision: 'test-2', _links: { self: link(port), 'rpt:changes': link(changes) } };
    state.save_state = 'saved';
    state.saved = saved;
    return { status: 201, json: saved };
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Review and save the port']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  const save = dialog.getByRole('button', { name: 'Save port', exact: true });
  await save.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(save).toBeEnabled();
  await expect(dialog.getByRole('button', { name: 'Read saved settings', exact: true })).toHaveCount(0);
  await save.click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(save).toBeEnabled();
  await expect(dialog.getByRole('button', { name: 'Read saved settings', exact: true })).toHaveCount(0);
  await save.click();
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(3);
});

test('commissioning waits for the saved port roster and omits read-only services before another port', async ({ page }) => {
  let published = false;
  const { dialog, writes } = await installCommissioning(page, { publishPort: () => published, linksOnlyRoster: true,
    phonePatch: true, phoneWritable: false, advertiseSite: false,
    interfaces: () => [radio, { ...radio, id: 'usb2', label: 'Spare radio' }] });
  await dialog.getByRole('combobox', { name: 'Radio interface', exact: true }).selectOption(radio.id);
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration', 'DTMF calibration', 'Review and save the port']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  await dialog.getByRole('button', { name: 'Save port', exact: true }).click();
  const refresh = dialog.getByRole('button', { name: 'Read current settings', exact: true });
  await expect(refresh).toBeEnabled();
  await expect(dialog.getByRole('heading', { name: 'PhonePatch' })).toHaveCount(0);
  published = true;
  await refresh.click();
  await expect(dialog.getByText('Port settings are active.', { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: 'Set up another port', exact: true }).click();
  await expect(dialog.getByRole('textbox', { name: 'Callsign', exact: true })).toHaveValue('');
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
  expect(writes.filter(({ path }) => path === phone)).toHaveLength(0);
});

test('commissioning keeps the interface usable after the initial noise check is refused', async ({ page }) => {
  let denyNoise = true;
  const { dialog, writes } = await installCommissioning(page, { commissioningResponse: ({ body }) => {
    if (denyNoise && body?.kind === 'noise') return { status: 403, json: { error: 'forbidden' } };
  } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await expect(dialog.getByRole('alert')).toContainText('The controller denied this request.');
  const measures = () => writes.filter(({ body }) => body?.action === 'measure').map(({ body }) => body.kind);
  expect(measures()).toEqual(['noise']);
  denyNoise = false;
  await dialog.getByRole('button', { name: 'Check receive noise again', exact: true }).click();
  await expect(dialog.getByRole('button', { name: 'Next', exact: true })).toBeEnabled();
  expect(measures()).toEqual(['noise', 'noise', 'squelch']);
});

test('commissioning stops a running receiver probe before requesting a transmit reference', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { noiseState: () => 'running',
    settings: { cos_source: 'hardware', cos_inverted: false } });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const inversion = dialog.getByRole('checkbox', { name: 'Invert carrier detect', exact: true });
  await inversion.check();
  const reference = dialog.getByRole('button', { name: 'Test transmit', exact: true });
  await reference.click();
  await expect(reference).toHaveAttribute('aria-pressed', 'true');
  const measures = writes.findIndex(({ body }) => body?.kind === 'noise');
  expect(writes.slice(measures + 1).map(({ body }) => body?.action)).toEqual(['stop', 'settings', 'test']);
  await reference.click();
  await expect(reference).toHaveAttribute('aria-pressed', 'false');
  await dialog.getByRole('button', { name: 'Next', exact: true }).click();
  await dialog.getByRole('combobox', { name: 'Squelch type' }).selectOption('ctcss');
  await dialog.getByRole('checkbox', { name: 'Require signaling on receive' }).check();
  await expect(dialog.getByRole('combobox', { name: 'Receive CTCSS source' })).toHaveValue('external');
});

test('commissioning waits for transmitter release before checking voice if the hardware becomes keyed', async ({ page }) => {
  let keyedOutsideSetup = false;
  let voice = { state: 'running', prompt: 'confirm_voice' };
  const { dialog, writes } = await installCommissioning(page, {
    progress: kind => kind === 'voice' ? voice : undefined,
    commissioningResponse: ({ method, path, body, state }) => {
      if (body?.action === 'stop') keyedOutsideSetup = false;
      if (keyedOutsideSetup && method === 'GET' && path === session) state.observations.physical_ptt = true;
    },
  });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  for (const heading of ['Configure the port', 'Receive voice calibration']) {
    await next.click();
    await expect(dialog.getByRole('heading', { name: heading, exact: true })).toBeFocused();
  }
  await expect(dialog.getByText(/hold push-to-talk and aim for at least 30 seconds.*keep speaking longer/i)).toBeVisible();
  keyedOutsideSetup = true;
  await page.waitForResponse(async response => response.request().method() === 'GET' && new URL(response.url()).pathname === session &&
    (await response.json()).observations.physical_ptt === true);
  const start = writes.length;
  await dialog.getByRole('button', { name: 'Start check', exact: true }).click();
  const prompt = dialog.locator('[role="status"][aria-live="polite"][aria-atomic="true"]');
  await expect(prompt).toHaveText('The receive level is in range. You can release push-to-talk now or keep speaking for a more accurate setting.');
  await expect(dialog.getByText('Verified', { exact: true })).toHaveCount(0);
  voice = { state: 'running', prompt: 'unkey_radio' };
  await expect(prompt).toHaveText('Release the test radio’s push-to-talk now.');
  voice = { state: 'passed' };
  await expect(dialog.getByText('Verified', { exact: true })).toBeVisible();
  expect(writes.slice(start).map(({ body }) => body?.action)).toEqual(['stop', 'measure']);
});

test('commissioning tests transmit-only DCS from the keyboard with live signaling gains and priority stop', async ({ page }) => {
  const enteredTest = Promise.withResolvers();
  const releaseTest = Promise.withResolvers();
  const enteredHeartbeat = Promise.withResolvers();
  const releaseHeartbeat = Promise.withResolvers();
  const releaseGain = Promise.withResolvers();
  let holdHeartbeat = false;
  const { dialog, writes } = await installCommissioning(page, {
    beforeSignaling: () => {
      enteredTest.resolve();
      return releaseTest.promise;
    },
    portIdentity: { operation: 'repeater' },
    beforeKeepalive: () => {
      if (!holdHeartbeat) return;
      enteredHeartbeat.resolve();
      return releaseHeartbeat.promise;
    },
    beforeTransmitGain: ({ tx_a_gain: level }) => level === 501 ? releaseGain.promise : undefined,
  });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await dialog.getByRole('combobox', { name: 'Transmit audio wiring', exact: true }).selectOption('a');
  await next.click();
  await dialog.getByLabel('Squelch type').selectOption('dcs');
  const transmit = dialog.getByRole('group', { name: 'Transmit signaling', exact: true });
  await transmit.getByLabel('Send signaling on transmit').check();
  const code = transmit.getByRole('combobox', { name: 'DCS code', exact: true });
  await expect(code.getByRole('option', { name: '025', exact: true })).toHaveAttribute('value', '025');
  await code.selectOption('025');
  await code.selectOption('');
  await code.selectOption('023');
  await transmit.getByRole('combobox', { name: 'DCS polarity', exact: true }).selectOption('I');
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeFocused();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'DTMF calibration', exact: true })).toBeFocused();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Set transmit signaling level' })).toBeFocused();
  expect(writes.find(({ body }) => body?.settings?.callsign)?.body.settings).toMatchObject({ mode: 'repeater' });
  expect(writes.find(({ body }) => body?.settings?.tone_family)?.body.settings).toMatchObject({
    tone_family: 'dcs', tx_tone_enabled: true, tx_dcs_code: '023I',
  });
  const toggle = dialog.getByRole('button', { name: 'Test transmit signaling', exact: true });
  const encoder = dialog.getByRole('slider', { name: /^Encoder output level/ });
  await expect(dialog.getByText(/configured tone or code with program audio muted/)).toBeVisible();
  await expect(dialog.getByText(/combined peak deviation/)).toHaveCount(0);
  await expect(encoder).toHaveValue('-20');
  const splitGain = dialog.getByRole('slider', { name: /^Output A gain/ });
  const firstTestWrite = writes.length;
  const relevantWrites = () => writes.slice(firstTestWrite);
  await expect(dialog.getByRole('button', { name: 'Stop test', exact: true })).toHaveCount(0);
  await toggle.focus();
  try {
    await page.keyboard.press('Space');
    await enteredTest.promise;
    await expect(toggle).toHaveAttribute('aria-pressed', 'false');
    await expect(toggle).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(encoder).toBeFocused();
    await page.keyboard.press('ArrowRight');
    await expect(encoder).toHaveValue('-19.9');
  } finally {
    releaseTest.resolve();
  }
  await expect(toggle).toHaveAttribute('aria-pressed', 'true');
  await expect(encoder).toBeFocused();
  const encoderWrites = () => relevantWrites().filter(({ body }) => body?.settings?.tx_signaling_level_dbfs != null)
    .map(({ body }) => body.settings.tx_signaling_level_dbfs);
  await expect.poll(encoderWrites).toEqual([-19.9]);
  holdHeartbeat = true;
  try {
    await enteredHeartbeat.promise;
    await expect(encoder).toBeFocused();
    await page.keyboard.press('ArrowRight');
    await expect(encoder).toHaveValue('-19.8');
    expect(encoderWrites()).toEqual([-19.9]);
  } finally {
    holdHeartbeat = false;
    releaseHeartbeat.resolve();
  }
  await expect.poll(encoderWrites).toEqual([-19.9, -19.8]);
  await page.keyboard.press('Shift+Tab');
  await expect(splitGain).toBeFocused();
  try {
    await page.keyboard.press('ArrowRight');
    await expect.poll(() => relevantWrites().some(({ body }) => body?.settings?.tx_a_gain === 501)).toBe(true);
    await page.keyboard.press('ArrowRight');
    await expect(splitGain).toHaveValue('502');
    await page.keyboard.press('Tab');
    await expect(encoder).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(toggle).toBeFocused();
    await page.keyboard.press('Space');
    expect(relevantWrites().some(({ body }) => body?.action === 'stop')).toBe(false);
  } finally {
    releaseGain.resolve();
  }
  await expect(toggle).toHaveAttribute('aria-pressed', 'false');
  await expect(toggle).toBeFocused();
  expect(relevantWrites().filter(({ body }) => ['test', 'stop'].includes(body?.action)).map(({ body }) => body))
    .toEqual([{ action: 'test', signal: 'signaling' }, { action: 'stop' }]);
  expect(relevantWrites().filter(({ body }) => body?.settings?.tx_a_gain != null).map(({ body }) => body.settings.tx_a_gain))
    .toEqual([501]);
});

test('commissioning opens optional PhonePatch only after the exact new port is active', async ({ page }) => {
  let active = false;
  const { dialog, writes } = await installCommissioning(page, { phonePatch: true, isActive: () => active });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await next.click();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeFocused();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'DTMF calibration', exact: true })).toBeFocused();
  await next.click();
  await dialog.getByRole('button', { name: 'Save port', exact: true }).click();
  await expect(dialog.getByText('Activation pending.', { exact: true })).toBeVisible();
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toHaveCount(0);
  active = true;
  await expect(dialog.getByRole('heading', { name: 'PhonePatch', exact: true })).toBeFocused();
  await dialog.getByLabel('Server', { exact: true }).fill('sip.example.invalid');
  await dialog.getByLabel('Username', { exact: true }).fill('fixture-operator');
  await dialog.getByLabel('Password', { exact: true }).fill('fixture-password');
  await next.click();
  await dialog.getByRole('button', { name: 'Finish', exact: true }).click();
  expect(writes.filter(({ path }) => path === phone)).toHaveLength(1);
  expect(writes.find(({ path }) => path === phone).body.configuration.provider).toMatchObject({
    server: 'sip.example.invalid', username: 'fixture-operator', protocol: 'sip', port: 5060,
  });
});

test('commissioning reports safe recovery when an idle save conflict follows a failed activation', async ({ page }) => {
  const { dialog, writes } = await installCommissioning(page, { conflict: { action: 'save', activation: 'failed' } });
  const next = dialog.getByRole('button', { name: 'Next', exact: true });
  await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
  await next.click();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'Receive voice calibration' })).toBeFocused();
  await next.click();
  await expect(dialog.getByRole('heading', { name: 'DTMF calibration', exact: true })).toBeFocused();
  await next.click();
  const save = dialog.getByRole('button', { name: 'Save port', exact: true });
  await save.click();
  await expect(dialog.getByRole('alert').getByText(/Restore the last working configuration/)).toBeVisible();
  await expect(save).toBeEnabled();
  expect(writes.filter(({ body }) => body?.action === 'save')).toHaveLength(1);
});

for (const { activation, message } of [
  { activation: 'recovery_required', message: /Restore the last working configuration/ },
  { activation: 'confirmed', message: /The controller is busy or the active configuration changed/ },
]) {
  test(`commissioning retains the right initial conflict message with ${activation} activation`, async ({ page }) => {
    const { dialog } = await installCommissioning(page, { conflict: { action: 'acquire', activation } });
    await dialog.getByRole('button', { name: 'Test interface', exact: true }).click();
    await expect(dialog.getByRole('alert').getByText(message)).toBeVisible();
    await expect(dialog.getByRole('heading', { name: 'Choose and test a radio interface' })).toBeVisible();
  });
}
