const groups = [
  ['general', ['radio']],
  ['radio', ['interface', 'tx-signaling', 'tx-audio', 'rx-signaling', 'rx-audio',
    'rig-timing', 'control', 'limits', 'power', 'memories', 'scan-lists']],
  ['accounts', ['peer-audio']],
  ['automation', ['command', 'macros', 'events', 'mailboxes', 'messages', 'identifiers',
    'announcements', 'tails', 'courtesies', 'telemetry-settings', 'permanent-groups']],
  ['equipment', ['inputs', 'sensors', 'outputs', 'fans', 'alarms']],
];
const settingsGroups = {
  'tx-signaling': 'transmit', 'tx-audio': 'transmit', 'rx-signaling': 'receive', 'rx-audio': 'receive',
  'rig-timing': 'rig', control: 'rig', limits: 'rig', power: 'rig', memories: 'rig', 'scan-lists': 'rig',
  inputs: 'inputs', sensors: 'inputs', outputs: 'outputs', fans: 'outputs',
};
export const collections = {
  ports: 'port', 'permanent-groups': 'permanent-group', macros: 'macro', events: 'event',
  mailboxes: 'mailbox', messages: 'message', identifiers: 'identifier', announcements: 'announcement',
  tails: 'tail', courtesies: 'courtesy', sensors: 'sensor', inputs: 'input', outputs: 'output',
  alarms: 'alarm', fans: 'fan',
};
export const protocols = new Set(['allstarlink', 'echolink', 'phone-patch']);
export const portOnlyTasks = new Set([...protocols, 'control', 'interface']);
export const configurationTaskKeys = new Set(['metadata', 'ports', 'accounts', ...groups.flatMap(([, names]) => names)]);
const taskNames = {
  radio: 'config-task-radio-settings', 'rig-timing': 'config-task-rig-timing', 'permanent-groups': 'config-task-permanent-connections',
  control: 'config-task-rig-control', limits: 'config-task-frequency-limits', power: 'config-task-transmit-power',
  command: 'config-task-dtmf-settings', identifiers: 'config-task-identifiers', 'phone-patch': 'config-task-phone-patch',
  'peer-audio': 'config-task-link-audio', tails: 'config-task-tail-messages', courtesies: 'config-task-courtesy-tones',
};

export const relationName = key => key === 'rig-timing' ? 'radio' : key;
const relations = (api, resource, name) => api.links(resource, 'rpt:' + name);

export function taskOptions(api, entry, owner, scope, family, names, t, label, protocolRoot) {
  const choices = names.flatMap(key => {
    if (scope === 'site' && portOnlyTasks.has(key)) return [];
    const relation = relationName(key);
    const [href] = [...relations(api, owner, relation), ...relations(api, protocolRoot, relation)];
    if (!href) return [];
    const title = taskNames[key] ? t(taskNames[key]) : label({ key: 'rpt:' + key });
    return [{ key, title, href, group: settingsGroups[key], member: collections[key] ?? (protocols.has(key) ? key : undefined) }];
  });
  if (family !== 'general') return choices;
  const [ports] = scope === 'site' ? relations(api, entry, 'ports') : [];
  return [
    { key: 'metadata', title: t('config-task-tab-general'), editors: [
      { key: 'metadata', title: t(scope === 'site' ? 'config-task-site-settings' : 'config-task-port-settings'), resource: owner },
      ...choices,
    ] },
    ...(ports ? [{ key: 'ports', title: t('config-ports'), href: ports, member: 'port' }] : []),
  ];
}

/** Show the same advertised settings in the menu and inside each editor. */
export function configurationMenu(api, entry, owner, scope, t, label) {
  if (!owner) return [];
  return groups.flatMap(([family, names]) => {
    const choices = taskOptions(api, entry, owner, scope, family, names, t, label);
    if (family === 'accounts' && scope !== 'site' && ['protocols', ...protocols].some(name => relations(api, owner, name).length)) {
      choices.unshift({ key: 'accounts', title: t('config-task-accounts') });
    }
    return choices.length ? [{ family, title: t('config-task-tab-' + family), choices }] : [];
  });
}
