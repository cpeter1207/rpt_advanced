export async function readRigOptions(api, entry, signal) {
  try {
    return (await api.follow(entry, 'rpt:rig-control-options', { signal }))?.body;
  } catch {
    signal?.throwIfAborted();
    return undefined;
  }
}

export async function readEffectiveRigControl(api, owner, signal) {
  const control = await api.follow(owner, 'rpt:control', { signal });
  return (await api.follow(control, 'rpt:effective', { signal }))?.body.effective ?? control?.body.configuration;
}

export function rigModelCapabilities(options, control) {
  const backend = control?.backend ?? 'hamlib';
  const model = control?.[backend]?.model;
  return options?.backends?.[backend]?.model_capabilities?.[model];
}

export function canChooseRigMode(model) {
  return model?.mode !== false && (!Array.isArray(model?.modes) || model.modes.length > 1);
}

export function rigModes(model, choices) {
  return Array.isArray(model?.modes) && choices
    ? choices.filter(mode => model.modes.includes(mode))
    : choices;
}
