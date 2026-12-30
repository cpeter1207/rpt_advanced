import { Fragment, useId, useRef, useState } from 'react';
import { schemaNode } from './authoring.js';

const sections = {
  allstarlink: [
    ['account', ['node_number', 'callsign']],
    ['directory', ['lookup_method', 'directory_file', 'static_nodes']],
    ['access', ['allow_nodes', 'deny_nodes']],
    ['registration', ['iax']],
    ['reporting', ['status_post']],
    ['jitter', ['jitter']],
  ],
  echolink: [
    ['account', ['node_number', 'callsign']],
    ['station', ['name', 'location', 'email', 'status_message', 'latitude', 'longitude', 'frequency_mhz', 'tone_hz',
      'power_w', 'antenna_height_m', 'antenna_gain_db', 'antenna_direction_deg']],
    ['connection', ['enabled', 'transport', 'bind_address', 'audio_port', 'directory_servers', 'aprs_server',
      'max_stations', 'max_pending_handshakes']],
    ['access', ['allow', 'deny']],
    ['announcements', ['announcement', 'telemetry', 'telemetry_dynamic']],
    ['timing', ['timing']],
    ['proxy', []],
    ['jitter', ['jitter']],
  ],
  'phone-patch': [
    ['account', ['server', 'port', 'username'], ['provider']],
    ['connection', ['protocol'], ['provider']],
    ['routing', ['playout_destination', 'isolate_peers']],
    ['access', ['allow_mailboxes', 'deny_mailboxes']],
    ['voice-activity', ['vad']],
    ['timing', ['timing']],
    ['jitter', ['jitter']],
  ],
  'echolink-proxy': [
    ['account', ['host', 'port']],
  ],
};

export function isProtocolAccount(profile) {
  return Object.hasOwn(sections, profile);
}

export const defaultPhonePort = protocol => ({ sip: 5060, iax2: 4569 })[protocol];

/** A setup account needs every advertised provider identity field. */
export function setupAccountSchema(schema, profile) {
  const requireFields = (descriptor, keys) => {
    const node = schemaNode(schema, descriptor);
    const fields = keys.filter(key => Object.hasOwn(node.properties ?? {}, key));
    return { ...node, required: [...new Set([...(node.required ?? []), ...fields])] };
  };
  const configuration = requireFields(schema.properties?.configuration,
    profile === 'phone-patch' ? ['provider'] : ['node_number', 'callsign']);
  if (profile === 'phone-patch' && configuration.properties?.provider) {
    const provider = requireFields(configuration.properties.provider, ['protocol', 'server', 'port', 'username']);
    const properties = { ...provider.properties };
    const protocol = schemaNode(schema, properties.protocol);
    const choices = protocol.enum;
    const selected = protocol.default ?? (choices && !choices.includes('sip') ? choices[0] : 'sip');
    if (properties.protocol) properties.protocol = { ...protocol, default: selected };
    if (properties.port) {
      const port = schemaNode(schema, properties.port);
      properties.port = { ...port, default: port.default ?? defaultPhonePort(selected) };
    }
    configuration.properties = { ...configuration.properties, provider: { ...provider, properties } };
  }
  return { ...schema, properties: { ...schema.properties, configuration } };
}

function advertisedDefault(root, descriptor) {
  const field = schemaNode(root, descriptor);
  if (field.readOnly || field.writeOnly) return undefined;
  if (field.default !== undefined) return structuredClone(field.default);
  if (!field.properties) return undefined;
  const fields = Object.entries(field.properties).flatMap(([key, child]) => {
    const value = advertisedDefault(root, child);
    return value === undefined ? [] : [[key, value]];
  });
  return fields.length ? Object.fromEntries(fields) : undefined;
}

/** Materialize safe creation defaults, with account identity supplied by the operator. */
export function accountCreationDefaults(profile, schema, draft) {
  if (profile !== 'echolink' && profile !== 'phone-patch') return draft;
  const properties = schemaNode(schema, schema.properties?.configuration).properties ?? {};
  const declared = {};
  for (const [, fields, parent] of sections[profile].slice(1)) {
    if (parent) continue;
    for (const key of fields) {
      const value = advertisedDefault(schema, properties[key]);
      if (value !== undefined) declared[key] = value;
    }
  }
  const configuration = { ...declared, ...draft.configuration };
  if (profile === 'echolink') {
    if (properties.enabled) configuration.enabled = true;
    if (properties.directory_servers) configuration.directory_servers ??=
      ['nasouth.echolink.org', 'naeast.echolink.org', 'servers.echolink.org', 'backup.echolink.org'];
    if (properties.allow) configuration.allow ??= [];
    if (properties.deny) configuration.deny ??= [];
  } else {
    const provider = schemaNode(schema, properties.provider).properties ?? {};
    configuration.provider = {
      ...(provider.protocol && { protocol: 'sip' }),
      ...(provider.port && { port: 5060 }),
      ...configuration.provider,
    };
    if (properties.playout_destination) configuration.playout_destination ??= 'local_and_links';
  }
  return { ...draft, configuration };
}

function DirectoryFile({ value, limit, update, readOnly, t }) {
  const id = useId();
  const revision = useRef(0);
  const [error, setError] = useState(null);
  const [fileName, setFileName] = useState(null);
  const upload = async event => {
    const input = event.currentTarget;
    const file = input.files[0];
    input.value = '';
    if (!file) return;
    const request = ++revision.current;
    setError(null);
    if (file.size > limit) {
      setError('config-asl-file-size');
      return;
    }
    try {
      const text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(await file.arrayBuffer());
      if (text.includes('\0')) throw new Error('invalid_text');
      if (request === revision.current && input.isConnected) {
        setFileName(file.name);
        update(text);
      }
    } catch {
      if (request === revision.current && input.isConnected) setError('config-asl-file-invalid');
    }
  };
  const download = () => {
    const url = URL.createObjectURL(new Blob([value], { type: 'text/plain;charset=utf-8' }));
    // The visible action is a button. Hand the temporary file URL to the browser download manager.
    const attachment = document.createElement('a');
    attachment.href = url;
    attachment.download = 'allstarlink-directory.conf';
    attachment.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  const hasFile = typeof value === 'string';
  return <fieldset>
    <legend>{t('config-asl-file')}</legend>
    {!readOnly && <div>
      <label htmlFor={id}>{t('config-asl-file-upload')}</label>{' '}
      <input type="file" id={id} onChange={upload} />
    </div>}
    {hasFile && fileName && <p>{t('config-asl-file-selected', { name: fileName })}</p>}
    <button type="button" disabled={!hasFile} onClick={download}>{t('config-asl-file-download')}</button>{' '}
    {!readOnly && hasFile && <button type="button" onClick={() => {
      revision.current++;
      setError(null);
      setFileName(null);
      update(undefined, true);
    }}>{t('config-asl-file-remove')}</button>}
    {error && <p role="alert">{t(error, { size: Math.floor(limit / 1024) })}</p>}
  </fieldset>;
}

/** Native disclosures retain a single draft and validate all fields on Save. */
export function ProtocolAccountSections({ profile, render, directory, password, extra, fieldsVersion, setupAccount, t }) {
  if (setupAccount) return <div key={fieldsVersion}>
    {profile === 'phone-patch' ? render(['server', 'username', 'protocol', 'port'], ['provider'])
      : render(sections[profile][0][1])}
    {password}
  </div>;
  return <div className="config-account-sections">
    {sections[profile].map(([key, fields, parent]) => key === 'proxy' ? <Fragment key={key}>{extra}</Fragment> :
      <details key={key} open={key === 'account'}>
        <summary>{t('config-account-section-' + key)}</summary>
        <div key={fieldsVersion}>
          {key === 'directory' && directory && <DirectoryFile {...directory} t={t} />}
          {render(fields, parent)}
          {key === 'account' && password}
        </div>
      </details>)}
  </div>;
}
