import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { HalError } from '../hal/client.js';
import { Activation, configurationConflict, Feedback } from './resource.jsx';
import { savedPortReceipt, useCommissioningSession } from './setup-radio-session.js';
import { isSa818, Sa818Setup } from './setup-sa818.jsx';
import { CalibrationStep, InterfaceStep, measurementPrompt, PortIdentityStep, PortSettingsStep, setupToneFamily, transmitProgress,
  TransmitToneStep, VerifyPortStep } from './setup-radio-steps.jsx';
import './setup-radio.css';

const limits = {
  capture_gain: [16, 999, 1, 500], tx_a_gain: [16, 999, 1, 500], tx_b_gain: [16, 999, 1, 500],
  rx_gain_db: [-30, 30, 0.1, 0], dtmf_gain_db: [-30, 30, 0.1, 0], ctcss_gain_db: [-30, 30, 0.1, 0],
  tx_signaling_level_dbfs: [-90, 0, 0.1, -20],
};

const affectedChecks = {
  capture_gain: ['voice', 'dtmf', 'dtmf_full', 'ctcss'], rx_gain_db: ['voice'], dtmf_gain_db: ['dtmf', 'dtmf_full'],
  ctcss_gain_db: ['ctcss'], tx_a_gain: ['reference', 'signaling'], tx_b_gain: ['reference', 'signaling'],
  tx_signaling_level_dbfs: ['signaling'], tone_output: ['reference', 'signaling'], tone_family: ['ctcss', 'signaling'],
  rx_tone_family: ['ctcss'], tx_tone_family: ['signaling'],
  rx_tone_enabled: ['ctcss'], rx_ctcss_hz: ['ctcss'], rx_ctcss_source: ['ctcss'],
  tx_tone_enabled: ['signaling'], tx_ctcss_hz: ['signaling'], tx_dcs_code: ['signaling'], deemphasis: ['voice'],
};

function availableInterfaces(resource) {
  return (resource.body.interfaces ?? []).filter(item => item.available === true && item.id && item.label);
}

function pendingSettings(current, applied) {
  return Object.fromEntries(Object.entries(current).filter(([key, value]) =>
    !Object.hasOwn(applied, key) || applied[key] !== value));
}

const setupErrors = {
  commissioning_ptt_not_released: 'config-radio-setup-ptt-not-released',
  commissioning_ptt_unavailable: 'config-radio-setup-ptt-unavailable',
  commissioning_sa818_unavailable: 'config-radio-setup-sa818-uncertain',
};

export function PortSetupWizard({ api, entry, collection, existingPorts, existingPort, t, closeRequest, onClose, onSaved, onNetworkHub, backAtStart }) {
  const form = useId();
  const stepHeading = useId();
  const stepProgress = useId();
  const heading = useRef(null);
  const initialDevices = availableInterfaces(collection);
  const modeWritable = !existingPort && !existingPorts && collection.body.site_mode_writable !== false;
  const chooseMode = modeWritable && initialDevices.length !== 1;
  const [stage, setStage] = useState('identity');
  const [identity, setIdentity] = useState({ callsign: '', name: '', mode: 'simplex', ...existingPort?.identity });
  const [mode, setMode] = useState(!modeWritable ? (collection.body.multiport ? 'multiple' : 'single')
    : chooseMode ? undefined : 'single');
  const [inventory, setInventory] = useState(collection);
  const devices = availableInterfaces(inventory);
  const [selected, setSelected] = useState(initialDevices.length === 1 ? initialDevices[0].id : '');
  const [manualOpen, setManualOpen] = useState(false);
  const [manual, setManual] = useState({ backend: 'alsa', device_identifier: '' });
  const [activeInterface, setActiveInterface] = useState();
  const [edits, setEdits] = useState({});
  const [liveGains, setLiveGains] = useState({});
  const [interfaceAction, setInterfaceAction] = useState();
  const [checks, setChecks] = useState({});
  const [transmitStarted, setTransmitStarted] = useState(false);
  const [sa818Cos, setSa818Cos] = useState(false);
  const [useSa818, setUseSa818] = useState(false);
  const [receipt, setReceipt] = useState();
  const [checkSave, setCheckSave] = useState(false);
  const [closing, setClosing] = useState(false);
  const [automaticCheck, setAutomaticCheck] = useState();
  const delivered = useRef(false);
  const radio = useCommissioningSession(api, entry, inventory);
  const { session, busy, error, run, command } = radio;
  const controlsBusy = radio.foregroundBusy || interfaceAction === 'change' || checkSave || Boolean(receipt);
  const transmitTestStep = stage === 'interface' || stage === 'signaling';
  const stopTest = useCallback(async signal => {
    setLiveGains({});
    const stopped = await command({ action: 'stop' }, signal);
    const reading = stopped.body.observations;
    if (reading?.ptt_requested || reading?.physical_ptt) throw new HalError('commissioning_ptt_not_released');
  }, [command]);
  const view = session?.body;
  const confirmedId = view?.interface?.selected_preset;
  const confirmedPreset = confirmedId && (view.interface.presets?.find(item => item.id === confirmedId) ??
    activeInterface?.presets?.find(item => item.id === confirmedId));
  const radioless = confirmedPreset?.radioless === true;
  const operation = radioless ? 'simplex' : identity.mode;
  const simplex = operation !== 'repeater';
  const externalChannelProgramming = confirmedPreset?.external_channel_programming === true;
  const sa818Supported = !radioless && !externalChannelProgramming && Array.isArray(view?.sa818_devices);
  const sa818Detected = sa818Supported && (confirmedPreset?.sa818 || isSa818(view.interface) || isSa818(activeInterface));
  const sa818Active = sa818Detected || useSa818 || Boolean(view?.sa818_channel || view?.sa818_program_uncertain);
  const frequencyReady = !sa818Active || Boolean(view?.sa818_channel) && !view?.sa818_program_uncertain &&
    (!simplex || view.sa818_channel.offset_hz === 0);
  const capabilities = view?.interface?.capabilities ?? activeInterface?.capabilities ?? {};
  const interfaceName = activeInterface?.label ?? view?.interface?.label;
  const pins = view?.interface?.control_pins ?? activeInterface?.control_pins ?? [];
  const draft = { tone_family: 'none', ...view?.settings, ...edits };
  const result = view?.result;
  const observations = view?.observations;
  const independentlyChecked = typeof observations?.hardware_cos_verified === 'boolean';
  const dspVerified = observations?.dsp_squelch_verified ?? checks.squelch === 'passed';
  const radioOwnsTone = !(dspVerified && draft.cos_source === 'dsp') && (sa818Active || sa818Cos || externalChannelProgramming);
  const measurementInProgress = result?.state === 'waiting' || result?.state === 'running';
  const transmitRequested = observations?.ptt_requested === true;
  const transmitting = transmitRequested || observations?.physical_ptt === true;
  const measureOnStage = stage === 'interface' ? ['noise', 'cos', 'squelch'].includes(result?.kind)
    : stage === result?.kind || stage === 'dtmf' && result?.kind === 'dtmf_full';
  const prompt = measureOnStage ? measurementPrompt(result, t, radioless) : undefined;
  const txProgress = transmitTestStep ? transmitProgress(observations, transmitStarted, t, radioless) : undefined;
  const actionPrompt = transmitting ? txProgress : prompt ?? txProgress;
  const setupError = radioless && error?.code === 'commissioning_ptt_unavailable'
    ? 'config-radio-setup-local-speaker-unavailable'
    : Object.hasOwn(setupErrors, error?.code) ? setupErrors[error.code] : undefined;
  const stages = ['identity', 'interface', ...(!radioless ? ['port'] : []), 'voice', ...(!radioless ? ['dtmf',
    ...(setupToneFamily(draft, 'rx') === 'ctcss' && draft.rx_ctcss_source === 'dsp' ? ['ctcss'] : []),
    ...(setupToneFamily(draft, 'tx') !== 'none' ? ['signaling'] : [])] : []), 'verify'];
  const step = stages.indexOf(stage) + 1;
  const pathKnown = !['identity', 'interface', 'port'].includes(stage);

  useLayoutEffect(() => { heading.current?.focus(); }, [stage]);
  useEffect(() => {
    if (!session && stage !== 'identity' && stage !== 'interface' && !receipt && !checkSave) setStage('interface');
  }, [session, stage, receipt, checkSave]);
  const checkKind = result?.kind;
  const checkState = result?.state;
  const dtmfDeemphasisChanged = observations?.dtmf_deemphasis_changed === true;
  useEffect(() => {
    if (checkKind && checkState) setChecks(current => ({ ...current, [checkKind]: checkState,
      ...(checkKind === 'dtmf_full' && (current.dtmf !== 'passed' || checkState === 'passed') && { dtmf: checkState }),
      ...(checkKind === 'dtmf' && checkState === 'passed' && dtmfDeemphasisChanged && {
        ...(current.voice === 'passed' && { voice: 'needs_verification' }),
        ...(current.dtmf_full === 'passed' && { dtmf_full: 'needs_verification' }),
      }),
    }));
  }, [checkKind, checkState, dtmfDeemphasisChanged]);
  useEffect(() => {
    if (busy || closing || interfaceAction || !transmitTestStep || !transmitRequested || document.hidden || !Object.keys(liveGains).length) return;
    void run(async signal => {
      setLiveGains({});
      await command({ action: 'settings', settings: liveGains }, signal);
      setEdits(current => pendingSettings(current, liveGains));
    });
  }, [busy, closing, interfaceAction, transmitTestStep, transmitRequested, liveGains, run, command]);
  const measureAutomatically = useCallback(async (kind, signal) => {
    setAutomaticCheck(kind);
    try {
      await command({ action: 'measure', kind }, signal);
    } catch (failure) {
      setAutomaticCheck(undefined);
      throw failure;
    }
  }, [command]);
  useEffect(() => {
    if (!automaticCheck || !frequencyReady || stage !== 'interface' || closing || busy || interfaceAction || transmitting ||
      checkKind !== automaticCheck || !['passed', 'needs_verification', 'not_applicable'].includes(checkState)) return;
    const tryDsp = automaticCheck === 'noise' && checkState === 'passed' && !observations?.adc_clipped && capabilities.dsp_squelch;
    const dspPassed = automaticCheck === 'squelch' && checkState === 'passed';
    const tryCarrier = automaticCheck !== 'cos' && capabilities.cos && !observations?.hardware_cos_verified &&
      (!dspPassed || independentlyChecked);
    if (tryDsp || tryCarrier) void run(signal => measureAutomatically(tryDsp ? 'squelch' : 'cos', signal));
    else {
      if (dspPassed && capabilities.cos) setChecks(current => ({ ...current, cos: current.cos ?? 'skipped' }));
      setAutomaticCheck(undefined);
    }
  }, [automaticCheck, busy, capabilities.cos, capabilities.dsp_squelch, checkKind, checkState, closing,
    frequencyReady, independentlyChecked, interfaceAction, measureAutomatically, observations?.adc_clipped, observations?.hardware_cos_verified,
    run, stage, transmitting]);

  useLayoutEffect(() => {
    const close = () => setClosing(true);
    closeRequest.current = close;
    // A wizard opened from Settings uses its enclosing dialog's history entry.
    const historyOwner = backAtStart ? null : globalThis;
    historyOwner?.addEventListener('popstate', close);
    return () => {
      closeRequest.current = null;
      historyOwner?.removeEventListener('popstate', close);
    };
  }, [closeRequest, backAtStart]);
  useEffect(() => {
    if (!closing || busy) return;
    setClosing(false);
    void run(radio.release).then(released => { if (released) onClose(); });
  }, [busy, closing, onClose, radio.release, run]);

  function updateIdentity(key, value) {
    setIdentity(current => ({ ...current, [key]: value,
      ...(key === 'callsign' && (!current.name || current.name === current.callsign) && { name: value }) }));
  }

  function update(key, value) {
    setAutomaticCheck(undefined);
    setEdits(current => ({ ...current, [key]: value }));
    const affected = affectedChecks[key];
    if (affected) {
      setChecks(current => ({ ...current, ...Object.fromEntries(affected.map(check => [check, 'needs_verification'])) }));
    }
  }

  function adjustTransmitGain(key, value) {
    if (transmitRequested) {
      setEdits(current => ({ ...current, [key]: value }));
    } else update(key, value);
    setLiveGains(current => ({ ...current, [key]: value }));
  }

  function selectReceiveQualifier(source) {
    setSa818Cos(source === 'sa818_audio_on');
    update('cos_source', source === 'sa818_audio_on' ? 'hardware' : source);
    if (source === 'sa818_audio_on') {
      update('cos_pin', null);
    }
    if (['hardware', 'sa818_audio_on'].includes(source) && observations?.hardware_cos_verified &&
      typeof observations.hardware_cos_inverted === 'boolean') update('cos_inverted', observations.hardware_cos_inverted);
    else if (source === 'sa818_audio_on') update('cos_inverted', true);
  }

  function identityChanges(body, nextOperation) {
    const desired = { ...identity, mode: nextOperation, ...(modeWritable && { multiport: mode === 'multiple' }) };
    return Object.fromEntries(Object.entries(desired).filter(([key, value]) => value !== body?.settings?.[key]));
  }

  async function applyDraft(signal) {
    const settings = { ...identityChanges(view, operation),
      ...Object.fromEntries(Object.entries(edits).filter(([, value]) => value !== undefined)) };
    if (Object.keys(settings).length) {
      await command({ action: 'settings', settings }, signal);
      setEdits(current => pendingSettings(current, settings));
      setLiveGains(current => pendingSettings(current, settings));
    }
  }

  const acquire = selection => void run(async signal => {
    setAutomaticCheck(undefined);
    const opened = await radio.acquire(selection, signal);
    if (!opened) return;
    if (selection.manual) {
      setSelected('');
      setActiveInterface({ label: selection.manual.device_identifier });
    } else setActiveInterface(selection.existing_port ? opened.body.interface : devices.find(item => item.id === selection.interface_id));
    setChecks({});
    setTransmitStarted(false);
    setSa818Cos(false);
    setUseSa818(false);
    setEdits({});
    setLiveGains({});
    setInterfaceAction(undefined);
    const selectedInterface = devices.find(item => item.id === selection.interface_id);
    const selectedPreset = (opened.body.interface?.presets ?? selectedInterface?.presets)?.find(item =>
      item.id === (opened.body.interface?.selected_preset ?? selection.preset));
    const settings = identityChanges(opened.body, selectedPreset?.radioless ? 'simplex' : identity.mode);
    if (Object.keys(settings).length) await command({ action: 'settings', settings }, signal);
    if (selectedPreset?.radioless) return;
    const sa818Devices = opened.body.sa818_devices;
    if (selectedPreset?.external_channel_programming || !Array.isArray(sa818Devices) ||
      !(selectedPreset?.sa818 || isSa818(opened.body.interface) || isSa818(selectedInterface))) {
      await measureAutomatically('noise', signal);
    } else if (sa818Devices.length === 1 && Object.hasOwn(opened.body, 'sa818_readback')) {
      await command({ action: 'read_sa818', device: sa818Devices[0] }, signal);
    }
  });

  const readInventory = useCallback(async signal => {
    const incoming = await api.get(collection.url, { signal });
    const compatible = availableInterfaces(incoming);
    setInventory(incoming);
    setSelected(current => compatible.some(item => item.id === current) ? current : compatible.length === 1 ? compatible[0].id : '');
  }, [api, collection.url]);
  const rescan = () => void run(readInventory);

  const runManual = operation => {
    setAutomaticCheck(undefined);
    void run(operation);
  };
  const test = testSignal => runManual(async signal => {
    if (measurementInProgress) await stopTest(signal);
    await applyDraft(signal);
    try {
      const started = await command({ action: 'test', signal: testSignal }, signal);
      if (started.body.observations?.ptt_requested && ['reference', 'signaling'].includes(testSignal)) {
        setChecks(current => ({ ...current, [testSignal]: 'passed' }));
      }
    } catch (failure) {
      if (failure.status === 503) throw new HalError('commissioning_ptt_unavailable', 503);
      throw failure;
    }
    setTransmitStarted(true);
  });
  const measure = kind => runManual(async signal => {
    if (transmitting) await stopTest(signal);
    await applyDraft(signal);
    if (kind === 'noise') await measureAutomatically(kind, signal);
    else await command({ action: 'measure', kind }, signal);
    setTransmitStarted(false);
  });
  const stop = () => setInterfaceAction(current => current ?? 'stop');

  const programSa818 = channel => runManual(async signal => {
    try {
      const programmed = await command({ action: 'program_sa818', channel }, signal);
      const configured = programmed.body.settings;
      if (configured && Object.hasOwn(configured, 'tx_preemphasis') && (!configured.tx_preemphasis || !configured.deemphasis)) {
        await command({ action: 'settings', settings: { tx_preemphasis: true, deemphasis: true } }, signal);
      }
    } catch (failure) {
      if (failure.status === 503) throw new HalError('commissioning_sa818_unavailable', 503);
      throw failure;
    }
    setChecks({});
    setTransmitStarted(false);
    await measureAutomatically('noise', signal);
  });

  const readSa818 = device => runManual(signal => command({ action: 'read_sa818', device }, signal));
  const confirmSa818 = device => runManual(async signal => {
    await command({ action: 'use_sa818', device }, signal);
    setChecks({});
    await measureAutomatically('noise', signal);
  });

  const changeInterface = () => {
    setAutomaticCheck(undefined);
    setInterfaceAction('change');
  };
  useEffect(() => {
    if (busy || closing || !transmitTestStep || !interfaceAction) return;
    setInterfaceAction(undefined);
    if (interfaceAction === 'stop') {
      void run(stopTest);
      return;
    }
    void run(async signal => {
      setAutomaticCheck(undefined);
      await stopTest(signal);
      await radio.release(signal);
      setActiveInterface(undefined);
      setUseSa818(false);
      await readInventory(signal);
    });
  }, [busy, closing, interfaceAction, radio.release, readInventory, run, stopTest, transmitTestStep]);

  const navigate = direction => {
    setAutomaticCheck(undefined);
    const target = stages[stages.indexOf(stage) + direction];
    if (!target || stage === 'identity' && !mode) return;
    if (!session) {
      setStage(target);
      return;
    }
    void run(async signal => {
      await stopTest(signal);
      if (direction > 0) await applyDraft(signal);
      setTransmitStarted(false);
      setStage(target);
    });
  };

  async function reconcile(signal) {
    const current = await radio.refresh(signal);
    const recovered = savedPortReceipt(api, current);
    if (recovered) {
      radio.noteSaved();
      setReceipt(recovered);
    }
    if (recovered || current?.body.save_state === 'idle') setCheckSave(false);
    return current?.body.save_state;
  }

  const save = () => void run(async signal => {
    await stopTest(signal);
    await applyDraft(signal);
    let outcomeError;
    try {
      const accepted = await command({ action: 'save' }, signal);
      if (accepted.body?.created && (accepted.location || api.links(accepted, 'self').length)) {
        radio.noteSaved();
        setReceipt(accepted);
        return;
      }
    } catch (failure) {
      if (failure.status >= 400 && failure.status < 500 && ![408, 409, 412, 425, 429].includes(failure.status)) throw failure;
      outcomeError = failure;
    }
    setCheckSave(true);
    if (await reconcile(signal) === 'idle') {
      if (!outcomeError) throw new HalError('invalid_response');
      throw await configurationConflict(api, entry, outcomeError, signal);
    }
  });

  const applyLevels = () => runManual(async signal => {
    const changeLivePolarity = result?.kind === 'cos' && !transmitting && Object.keys(edits).length === 1 &&
      typeof edits.cos_inverted === 'boolean' && edits.cos_inverted !== view?.settings?.cos_inverted;
    if (measurementInProgress && !changeLivePolarity) await stopTest(signal);
    await applyDraft(signal);
  });
  const common = { t, draft, update, busy: controlsBusy, capabilities, observations, radioless,
    test, measure, stop, applyLevels, limits, transmitting };
  const radioFrequencyPanel = sa818Supported && <Sa818Setup key={session.url} t={t}
    active={sa818Active} detected={sa818Detected} devices={view.sa818_devices} reading={view.sa818_channel} simplex={simplex}
    readback={view.sa818_readback} readbackStatus={view.sa818_read_status}
    uncertain={view.sa818_program_uncertain} busy={controlsBusy || transmitting}
    select={setUseSa818} program={programSa818} read={readSa818} useExisting={confirmSa818} />;
  return <section className="radio-setup" aria-labelledby={stepHeading}>
    {step > 0 && <p id={stepProgress} className="setup-progress">
      {t(pathKnown ? 'config-radio-setup-progress-total' : 'config-radio-setup-progress', { step, total: stages.length })}
    </p>}
    <h3 id={stepHeading} ref={heading} tabIndex={-1} aria-describedby={step > 0 ? stepProgress : undefined}>
      {t('config-radio-setup-step-' + (stage === 'voice' && radioless ? 'microphone' : stage))}
    </h3>
    {setupError ? <p role="alert">{t(setupError)}</p> : <Feedback error={error} t={t} />}
    {stage === 'identity' && !session && onNetworkHub && <button type="button" disabled={controlsBusy} onClick={onNetworkHub}>
      {t('config-port-factory-network-hub')}
    </button>}
    {stage === 'identity' && <PortIdentityStep {...{ identity, radioless, chooseMode, mode, setMode, form, t }} portModes={collection.body.port_modes}
      update={updateIdentity} busy={controlsBusy} advance={() => navigate(1)} />}
    {stage === 'interface' && <InterfaceStep {...{ ...common, devices, selected, setSelected, manual, setManual, manualOpen,
      rescan, acquire, changeInterface, pins, sa818Cos, selectReceiveQualifier, confirmedPreset, checks, adjustTransmitGain,
      transmitRequested, radioFrequencyPanel, frequencyReady, checkingReceiver: Boolean(automaticCheck), radioOwnsTone,
      interfaceName, existingPort }}
      toggleManual={() => setManualOpen(value => !value)} session={view} />}
    {stage === 'port' && <PortSettingsStep {...{ ...common, form }}
      advance={() => navigate(1)} />}
    {['voice', 'dtmf', 'ctcss'].includes(stage) && <CalibrationStep {...common} step={stage} result={result} checks={checks} radioOwnsTone={radioOwnsTone} />}
    {stage === 'signaling' && <TransmitToneStep {...common} adjustTransmitGain={adjustTransmitGain} />}
    {stage === 'verify' && <VerifyPortStep {...{ identity, operation, interfaceName, checks, draft, capabilities, radioless, t }} />}
    <p className="setup-action-prompt" role="status" aria-live="polite" aria-atomic="true">{actionPrompt}</p>
    {receipt ? <Activation {...{ api, receipt, t }} onActive={() => {
      if (delivered.current) return;
      delivered.current = true;
      onSaved(receipt, mode === 'multiple');
    }} /> : checkSave ? <>
      <p role="status">{t('config-radio-setup-save-check')}</p>
      <button type="button" disabled={busy} onClick={() => void run(reconcile)}>{t('config-readback-refresh')}</button>
    </> : <div className="config-account-actions">
      {existingPort && session && <button type="button" disabled={controlsBusy} onClick={() => setClosing(true)}>
        {t('config-radio-setup-retest-cancel')}
      </button>}
      {(step > 1 || backAtStart) && <button type="button" disabled={controlsBusy}
        onClick={() => step > 1 ? navigate(-1) : setClosing(true)}>{t('config-setup-service-back')}</button>}
      {stage === 'verify' ? <button className="setup-primary-action" type="button" disabled={controlsBusy || !session}
        onClick={save}>{t('config-radio-setup-save')}</button>
        : stage === 'identity' || stage === 'port' ? <button className="setup-primary-action" type="submit" form={form}
          disabled={controlsBusy || !mode}>{t('config-setup-service-next')}</button>
          : <button className="setup-primary-action" type="button"
            disabled={controlsBusy || !session || stage === 'interface' && (!frequencyReady || Boolean(automaticCheck))}
            onClick={() => navigate(1)}>{t('config-setup-service-next')}</button>}
    </div>}
  </section>;
}
