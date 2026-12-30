const groups = [
  ['general', ['radio', 'tx-hangtimes', 'telemetry-settings']],
  ['radio', ['interface', 'tx-signaling', 'tx-audio', 'rx-signaling', 'rx-audio',
    'control', 'rig-settings', 'memories', 'scanning']],
  ['accounts', ['allstarlink-codecs', 'peer-audio']],
  ['automation', ['command', 'macros', 'events', 'messages', 'identifiers',
    'announcements', 'tails', 'courtesies', 'mailboxes', 'permanent-groups']],
  ['equipment', ['devices', 'inputs', 'sensors', 'outputs', 'fans', 'alarms']],
];
const settingsGroups = {
  'tx-signaling': 'transmit', 'tx-audio': 'transmit', 'rx-signaling': 'receive', 'rx-audio': 'receive',
  control: 'rig', 'rig-settings': 'rig', memories: 'rig', scanning: 'rig',
  inputs: 'inputs', sensors: 'inputs', outputs: 'outputs', fans: 'outputs',
};
export const collections = {
  ports: 'port', 'permanent-groups': 'permanent-group', macros: 'macro', events: 'event',
  mailboxes: 'mailbox', messages: 'message', identifiers: 'identifier', announcements: 'announcement',
  tails: 'tail', courtesies: 'courtesy', sensors: 'sensor', inputs: 'input', outputs: 'output',
  alarms: 'alarm', fans: 'fan', devices: 'device',
};
const sharedEquipment = new Set(['devices', 'inputs', 'sensors', 'outputs', 'fans']);
export const protocols = new Set(['allstarlink', 'echolink', 'phone-patch']);
export const portOnlyTasks = new Set([...protocols, 'echolink-proxy', 'control', 'interface']);
export const configurationTaskKeys = new Set(['setup-wizard', 'metadata', 'ports', 'accounts', ...groups.flatMap(([, names]) => names)]);
const taskNames = {
  devices: 'config-equipment-devices', 'tx-hangtimes': 'config-tx-hangtimes',
  'allstarlink-codecs': 'config-asl-codec-settings',
  radio: 'config-task-radio-settings', 'rig-timing': 'config-task-rig-timing', 'permanent-groups': 'config-task-permanent-connections',
  control: 'config-task-rig-control', limits: 'config-task-frequency-limits', power: 'config-task-transmit-power',
  'rig-settings': 'config-task-rig-settings', 'memory-settings': 'config-task-memory-settings',
  scanning: 'config-task-scanning', 'scan-timing': 'config-task-scan-timing',
  command: 'config-task-dtmf-settings', macros: 'config-task-command-macros', events: 'config-task-scheduled-events',
  announcements: 'config-task-periodic-announcements', identifiers: 'config-task-identifiers', 'phone-patch': 'config-task-phone-patch',
  'peer-audio': 'config-task-link-audio', tails: 'config-task-tail-messages', courtesies: 'config-task-courtesy-tones',
};

const rigSections = {
  'rig-settings': ['limits', 'rig-timing', 'power'],
  memories: ['memories', 'memory-settings'],
  scanning: ['scan-lists', 'scan-timing'],
};
const sectionProjections = {
  'rig-timing': 'radio', 'memory-settings': 'radio', 'scan-timing': 'radio',
  'tx-hangtimes': 'tx-signaling', 'rx-bindings': 'rx-signaling', 'tx-bindings': 'tx-signaling',
  'output-assignments': 'tx-audio',
};
export const relationName = key => sectionProjections[key] ?? key;
const relations = (api, resource, name) => api.links(resource, 'rpt:' + name);
const singlePortScope = (scope, site) => scope !== 'site' && site?.body.configuration?.multiport === false;

export function taskOptions(api, entry, owner, scope, family, names, t, label, protocolRoot, site = scope === 'site' ? owner : undefined) {
  const titleFor = key => taskNames[key] ? t(taskNames[key]) : label({ key: 'rpt:' + key });
  const editorsFor = key => {
    if (key === 'mailboxes' && relations(api, entry, 'access-roles').length) return [];
    if (key === 'allstarlink-codecs' && scope !== 'site') return [];
    if (scope === 'site' && portOnlyTasks.has(key)) return [];
    const relation = relationName(key);
    const shared = sharedEquipment.has(key) && relations(api, site, 'devices').length > 0;
    const source = shared ? site : owner;
    const [href] = [...relations(api, source, relation), ...relations(api, protocolRoot, relation)];
    if (!href) return [];
    const title = titleFor(key);
    const choice = { key, title, href, group: settingsGroups[key], member: collections[key] ?? (protocols.has(key) ? key : undefined) };
    if (shared) return [{ ...choice, scope: 'site', owner: site }];
    if (key === 'interface') {
      const sharedInterface = relations(api, site, 'devices').length > 0;
      const routed = sharedInterface ? ['rx-bindings', 'tx-bindings', 'output-assignments'] : ['output-assignments'];
      const editors = routed.flatMap(key => {
        const [binding] = relations(api, owner, relationName(key));
        return binding ? [{ key, title: t('config-task-' + key), href: binding }] : [];
      });
      return [{ ...choice, editors: [{ ...choice, sharedInterface }, ...editors] }];
    }
    return [choice];
  };
  const choices = names.flatMap(key => {
    if (!Object.hasOwn(rigSections, key)) return editorsFor(key);
    const editors = rigSections[key].flatMap(editorsFor);
    return editors.length ? [{ key, title: titleFor(key), group: settingsGroups[key], editors, collapsible: true }] : [];
  });
  if (family !== 'general') return choices;
  const [ports] = scope === 'site' ? relations(api, entry, 'ports') : [];
  const [commissioning] = scope === 'site' ? [] : relations(api, owner, 'commissioning');
  return [
    ...(commissioning ? [{ key: 'setup-wizard', title: t('config-task-setup-wizard'), href: commissioning }] : []),
    { key: 'metadata', title: t('config-task-tab-general'), editors: [
      { key: 'metadata', title: t(scope === 'site' ? 'config-task-site-settings' : 'config-task-port-settings'),
        resource: owner, radioMetadata: singlePortScope(scope, site) },
      ...choices,
    ] },
    ...(ports ? [{ key: 'ports', title: t('config-ports'), href: ports, member: 'port' }] : []),
  ];
}

/** Show the same advertised settings in the menu and inside each editor. */
export function configurationMenu(api, entry, owner, scope, t, label, site) {
  if (!owner) return [];
  const singlePort = singlePortScope(scope, site);
  return groups.flatMap(([family, names]) => {
    if (singlePort && ['automation', 'equipment'].includes(family)) return [];
    const tasks = singlePort && family === 'general' ? ['radio'] : names;
    const choices = taskOptions(api, entry, owner, scope, family, tasks, t, label, undefined, site);
    if (family === 'accounts' && scope !== 'site' && ['protocols', ...protocols].some(name => relations(api, owner, name).length)) {
      choices.unshift({ key: 'accounts', title: t('config-task-accounts') });
    }
    return choices.length ? [{ family, title: t('config-task-tab-' + family), choices }] : [];
  });
}

/** Present the sole port's real editors in the site workspace without changing ownership. */
export function singlePortSettings(api, entry, port, site, parts, t, label) {
  const scope = port.body.id;
  const sections = configurationMenu(api, entry, port, scope, t, label, site);
  const general = sections.find(section => section.family === 'general').choices;
  const radio = sections.find(section => section.family === 'radio');
  const links = sections.find(section => section.family === 'accounts');
  const scoped = choice => ({
    ...choice, owner: port, target: { task: choice.key, scope }, parts: parts?.[choice.key] ?? [],
  });
  return [
    { family: 'radio', title: t('config-task-tab-radio'), choices: [
      ...general.map(choice => choice.key === 'metadata' ? { ...choice, title: t('config-task-port-settings') } : choice),
      ...(radio?.choices ?? []),
    ].map(scoped) },
    ...(links ? [{ ...links, choices: links.choices.map(scoped) }] : []),
  ];
}
