import { useEffect, useRef, useState } from 'react';
import { entityName, publicName } from '../display-names.js';
import {
  discoverOperationRequest, operationNeedsAttention, operationOwner, sameOperationOwner, submitPortOperation,
} from '../hal/operations.js';
import { ActionMenu } from './action-menu.jsx';
import { useDisplay } from '../status/display.jsx';
import { schemaNode, settingsRevisionMatches } from './authoring.js';
import { SettingsModal } from './modal.jsx';
import { Activation, Feedback, useRead } from './resource.jsx';

const phone = 'phone-patch';
const livePhonePhases = new Set(['private', 'authenticating', 'authenticated', 'attached', 'connected']);

export function accountStatus(port, family, account) {
  const telephone = family === phone;
  const registrations = telephone ? port?.phone_patch?.registrations : port?.link_registrations?.registrations;
  const registration = registrations?.[account];
  const records = telephone
    ? Object.entries(port?.phone_patch?.calls ?? {}).filter(([, row]) => row.account === account)
    : Object.entries(port?.links ?? {}).filter(([, row]) => row.type === family);
  const connections = records.filter(([, row]) => telephone
    ? row.attached === true || livePhonePhases.has(row.phase)
    : row.state === 'connected');
  const permanent = connections.filter(([, row]) => row.permanent === true).length;
  return {
    registered: registration?.registered,
    connections, permanent, temporary: connections.length - permanent,
    paused: registration?.permanent_links_paused ?? records.some(([, row]) => row.state === 'paused' && row.permanent === true),
  };
}

function operationVariant(controls, name, field, value) {
  return controls?.actions.get(name)?.find(variant => {
    if (!field) return true;
    const descriptor = variant.properties[field];
    if (!descriptor) return false;
    const shape = schemaNode(controls.schema, descriptor);
    return value === undefined || shape.const === value || shape.enum?.includes(value);
  });
}

function targetParameter(family, number) {
  return family === 'echolink' ? '3' + String(Number(number)).padStart(6, '0') : number;
}

async function readOwner(api, owner, signal) {
  const active = operationOwner(await api.follow(owner, 'rpt:status', { signal }));
  if (!active) throw { status: 409 };
  return active;
}

export function useAccountLinkActions({ api, entry, owner, active, activity }) {
  const result = useRead(signal => active ? discoverOperationRequest(api, entry, signal) : undefined,
    [active, api, entry]);
  const request = useRef(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(null);
  const [receipt, setReceipt] = useState(null);
  const controls = result.data;
  const current = active && activity && !activity.stale && !['loading', 'denied', 'removed'].includes(activity.phase)
    ? activity.latestCut ?? activity.cut : null;
  useEffect(() => {
    setBusy(false);
    return () => {
      request.current?.abort();
      request.current = null;
    };
  }, [active, api, owner]);
  const reset = () => { if (!request.current) { setError(null); setReceipt(null); } };
  return {
    variant: (name, field, value) => operationVariant(controls, name, field, value),
    available: Boolean(controls && current),
    busy, error: error ?? result.error, receipt, reset,
    readOwner: signal => readOwner(api, owner, signal),
    async submit(action, confirmedOwner) {
      if (!controls || !current || request.current) return;
      const actionRequest = new AbortController();
      const { signal } = actionRequest;
      request.current = actionRequest;
      setBusy(true);
      setError(null);
      setReceipt(null);
      try {
        const ownerNow = await readOwner(api, owner, signal);
        if ((confirmedOwner && !sameOperationOwner(confirmedOwner, ownerNow))
          || (current.active_revision && current.active_revision !== ownerNow.active_revision)) throw { status: 409 };
        await submitPortOperation(api, entry, controls.operations, {
          action, targets: [owner.body.id], expected_active_revision: ownerNow.active_revision,
        }, signal, setReceipt);
      } catch (error) {
        if (!signal.aborted) setError(error);
      } finally {
        if (request.current === actionRequest) {
          request.current = null;
          setBusy(false);
        }
      }
    },
  };
}

export function AccountOperationFeedback({ actions, t, label }) {
  const receipt = actions.receipt;
  return <>
    <Feedback error={actions.error} t={t} />
    {receipt && <p role={operationNeedsAttention(receipt.state) ? 'alert' : undefined}>
      {t('connections-receipt', { state: label({ key: 'state', value: receipt.state }) ?? t('config-not-set') })}
    </p>}
  </>;
}

export function accountConnectionOptions(family, status, actions, open, t) {
  const telephone = family === phone;
  const can = (name, field, value) => actions.available && actions.variant(name, field, value);
  const pause = status.paused ? 'resume_permanent_links' : 'pause_permanent_links';
  const dial = telephone ? 'phone_dial' : 'connect';
  const hangup = telephone ? { action: 'phone_hangup', parameter: 'all' } : { action: 'disconnect_all', link_type: family };
  const confirm = command => { actions.reset(); open({ kind: 'confirm', command }); };
  const connect = command => { actions.reset(); open({ kind: 'connect', command }); };
  return [
    { key: 'connections', label: t('config-account-connections'), dialog: true, activate: () => open({ kind: 'connections' }) },
    { key: 'edit', label: t('config-account-edit'), dialog: true, activate: () => open({ kind: 'edit' }) },
    ...(!telephone ? [{
      key: 'permanent', label: t(status.paused ? 'config-account-resume' : 'config-account-pause'),
      disabled: !can(pause, 'link_type', family) || actions.busy,
      activate: () => actions.submit({ action: pause, link_type: family }),
    }] : []),
    { key: 'disconnect-all', label: t('config-account-disconnect-all'), dialog: true,
      disabled: !status.connections.length || actions.busy
        || !can(hangup.action, telephone ? 'parameter' : 'link_type', telephone ? undefined : family),
      activate: () => confirm(hangup) },
    { key: 'connect', label: t('config-account-connect'), dialog: true, disabled: !can(dial) || actions.busy,
      activate: () => connect(dial) },
    ...(!telephone ? [{ key: 'connect-permanent', label: t('config-account-connect-permanent'), dialog: true,
      disabled: !can('connect_permanent') || actions.busy, activate: () => connect('connect_permanent') }] : []),
  ];
}

function ConnectionTable({ title, family, status, actions, onConfirm, t, label, locale }) {
  const { text } = useDisplay({ t, label, locale });
  const telephone = family === phone;
  return status.connections.length
    ? <div className="config-connection-table"><table className="status-table">
      <caption className="status-table-caption">{title}</caption>
      <thead><tr>
        <th scope="col">{t(telephone ? 'config-account-call' : 'config-account-link')}</th>
        <th scope="col">{t('status-column-direction')}</th>
        <th scope="col">{t(telephone ? 'status-column-state' : 'status-link-mode')}</th>
        {!telephone && <th scope="col">{t('config-account-type')}</th>}
        <th scope="col">{t('config-account-receive')}</th>
        <th scope="col">{t('config-account-action')}</th>
      </tr></thead>
      <tbody>{status.connections.map(([id, row]) => {
        const name = entityName(row) ?? t(telephone ? 'status-unnamed-call' : 'status-unnamed-peer');
        const canAddress = telephone ? typeof row.call_id === 'string' && row.call_id.length > 0
          : /^[0-9]+$/.test(String(row.node ?? ''))
            && (family !== 'allstarlink' || !/^3[0-9]{6,}$/.test(String(row.node)));
        const parameter = telephone ? row.call_id : targetParameter(family, String(row.node ?? ''));
        const remove = telephone ? 'phone_hangup' : row.permanent ? 'disconnect_permanent' : 'disconnect';
        const muted = row.muted;
        const options = [
          { key: 'disconnect', label: t('config-account-disconnect'), dialog: true,
            disabled: !canAddress || !actions.available || actions.busy
              || !actions.variant(remove, telephone ? 'parameter' : undefined),
            activate: () => onConfirm({ action: remove, parameter }, name, id, row.connection_generation ?? row.generation) },
          ...(!telephone && actions.variant('rx_mute_toggle', 'target', 'peer') ? [{
            key: 'mute', label: t(muted ? 'config-account-unmute' : 'config-account-mute'),
            disabled: !canAddress || !actions.available || actions.busy,
            activate: () => actions.submit({ action: 'rx_mute_toggle', target: 'peer', parameter }),
          }] : []),
        ];
        return <tr key={id}>
          <th scope="row">{name}</th>
          <td>{text('direction', row.direction)}</td>
          <td>{telephone ? text('phase', row.phase) : text('mode', row.mode)}</td>
          {!telephone && <td>{t(row.permanent ? 'config-account-permanent' : 'config-account-temporary')}</td>}
          <td>{muted ? t('config-account-muted') : text('active', row.active)}</td>
          <td><ActionMenu name={name} title={t('config-account-actions-for', { name })} items={options} t={t} /></td>
        </tr>;
      })}</tbody>
    </table></div>
    : <p>{t('config-account-no-connections')}</p>;
}

async function readLinkGroups(api, entry, owner, signal) {
  const collection = await api.follow(owner, 'rpt:permanent-groups', { signal });
  if (!collection) return;
  const [effective, methods] = await Promise.all([
    api.follow(collection, 'rpt:effective', { signal }), api.methods(entry, collection),
  ]);
  if (!effective) return;
  const readItems = resource => Promise.all(api.links(resource, 'item').map(url => api.get(url, { signal })));
  const [local, resolved] = await Promise.all([readItems(collection), readItems(effective)]);
  if (!settingsRevisionMatches(collection, effective, ...local, ...resolved)) throw { status: 409 };
  const options = await Promise.all(resolved.map(async ({ body }, index) => {
    const { group_name, remote_node } = body.effective ?? {};
    if (typeof body.key !== 'string' || !body.key || !Array.isArray(remote_node)) return;
    const authored = local.find(item => item.body.key === body.key);
    if (authored ? !(await api.methods(entry, authored)).has('PATCH') : !methods.has('POST')) return;
    return { key: body.key, group_name, remote_node, authored, index };
  }));
  return { collection, options: options.filter(Boolean) };
}

function canonicalMember(number) {
  return /^3[0-9]{6,}$/.test(number) ? targetParameter('echolink', number.slice(1)) : number;
}

function useLinkGroup({ api, entry, owner, active }) {
  const result = useRead(signal => active ? readLinkGroups(api, entry, owner, signal) : undefined,
    [api, entry, owner, active]);
  const [selected, setSelected] = useState('');
  const [error, setError] = useState(null);
  const [receipt, setReceipt] = useState(null);
  const [alreadyMember, setAlreadyMember] = useState(false);
  const [busy, setBusy] = useState(false);
  const pending = useRef(null);
  useEffect(() => () => pending.current?.abort(), []);

  return {
    options: result.data?.options ?? [], selected, error: error ?? result.error, receipt, alreadyMember, busy,
    select(key) {
      setSelected(key);
      setError(null);
      setAlreadyMember(false);
    },
    async save(parameter) {
      const group = result.data?.options.find(option => option.key === selected);
      if (!group || pending.current || receipt) return;
      if (group.remote_node.some(node => canonicalMember(node) === parameter)) {
        setAlreadyMember(true);
        return;
      }
      const request = new AbortController();
      const { signal } = request;
      pending.current = request;
      setBusy(true);
      setError(null);
      setAlreadyMember(false);
      try {
        const remote_node = [...group.remote_node, parameter];
        const target = group.authored ?? result.data.collection;
        const body = group.authored ? [{ op: 'add', path: '/configuration/remote_node', value: remote_node }]
          : { key: group.key, configuration: {
            ...(group.group_name !== undefined && { group_name: group.group_name }), remote_node,
          } };
        const saved = await api.write(entry, target, group.authored ? 'PATCH' : 'POST', {
          etag: target.etag, signal, body,
        });
        if (!signal.aborted) setReceipt(saved);
      } catch (error) {
        if (!signal.aborted) setError(error);
      } finally {
        pending.current = null;
        if (!signal.aborted) setBusy(false);
      }
    },
  };
}

function OperationDialog({ command, confirmation, target, changed, family, actions, onClose, t, label,
  api, entry, owner, returnFocusFallback }) {
  const authority = useRead(signal => confirmation ? actions.readOwner(signal) : undefined, [confirmation]);
  const [number, setNumber] = useState('');
  const [mode, setMode] = useState('transceive');
  const [invalid, setInvalid] = useState(false);
  const telephone = family === phone;
  const permanent = command === 'connect_permanent';
  const group = useLinkGroup({ api, entry, owner, active: permanent });
  const busy = actions.busy || group.busy;
  const choices = actions.variant(command)?.properties.mode?.enum ?? [];
  const selected = choices.includes(mode) ? mode : choices[0];
  const title = confirmation ? t(target ? 'config-account-disconnect' : 'config-account-disconnect-all')
    : t(permanent ? 'config-account-connect-permanent' : 'config-account-connect');
  return <SettingsModal title={title} t={t} onClose={onClose} returnFocusFallback={returnFocusFallback}>
    <Feedback error={authority.error} t={t} />
    {confirmation && changed && !actions.busy && !actions.receipt && <p role="alert">
      {t(target ? 'config-account-connection-changed' : 'config-account-no-connections')}
    </p>}
    <AccountOperationFeedback {...{ actions, t, label }} />
    <Feedback error={group.error} t={t} />
    {group.receipt && <Activation api={api} receipt={group.receipt} t={t} />}
    {group.alreadyMember && <p>{t('config-account-already-in-group')}</p>}
    <form onSubmit={event => {
      event.preventDefault();
      if (confirmation && (!authority.data || changed)) return;
      if (!confirmation && !telephone && (family === 'echolink'
        ? Number(number) === 0 || Number(number) > 4294967295
        : /^3[0-9]{6,}$/.test(number))) {
        setInvalid(true);
        return;
      }
      if (group.selected) {
        void group.save(targetParameter(family, number));
        return;
      }
      const action = confirmation ? command : {
        action: command, parameter: targetParameter(family, number), ...(selected ? { mode: selected } : {}),
      };
      actions.submit(action, authority.data);
    }}>
      {confirmation
        ? <p>{t(target ? 'config-account-confirm-peer' : 'config-account-confirm-all', target ? { name: target } : undefined)}</p>
        : <>
          <label>
            {t(telephone ? 'config-account-phone-number' : 'config-account-node-number')}
            <input type="text" required value={number} aria-invalid={invalid || undefined} onChange={event => {
              setInvalid(false);
              setNumber(event.target.value);
            }}
              inputMode={telephone ? 'tel' : 'numeric'} autoComplete="off"
              pattern={telephone ? '[0-9*#+]{1,64}' : family === 'echolink' ? '[0-9]{1,10}' : '[0-9]{1,63}'}
              maxLength={telephone ? 64 : family === 'echolink' ? 10 : 63} />
          </label>
          {invalid && <p role="alert">{t('config-account-invalid-node')}</p>}
          {group.options.length > 0 && <label>
            {t('config-account-link-group')}
            <select value={group.selected} disabled={busy || Boolean(group.receipt)} onChange={event => group.select(event.target.value)}>
              <option value="">{t('config-account-no-group')}</option>
              {group.options.map(({ key, group_name, index }) => <option key={key} value={key}>
                {publicName(group_name, key) ?? t('config-task-unnamed', { number: index + 1 })}
              </option>)}
            </select>
          </label>}
          {!group.selected && choices.length > 0 && <label>
            {t('config-account-mode')}
            <select value={selected} onChange={event => setMode(event.target.value)}>
              {choices.map(choice => <option key={choice} value={choice}>{label({ key: 'mode', value: choice }) ?? choice}</option>)}
            </select>
          </label>}
        </>}
      <button type="submit" disabled={busy || group.receipt || !actions.available || (confirmation && (!authority.data || changed || Boolean(actions.receipt)))}>
        {title}
      </button>
    </form>
  </SettingsModal>;
}

export function AccountConnectionDialog({ dialog, title, family, status, actions, onClose, t, label, locale, api, entry, owner }) {
  const [peer, setPeer] = useState(null);
  const headingFocus = useRef(null);
  if (dialog.kind !== 'connections') return <OperationDialog {...{ api, entry, owner }} command={dialog.command} family={family} actions={actions}
    confirmation={dialog.kind === 'confirm'} changed={status.connections.length === 0} onClose={onClose} t={t} label={label} />;
  const heading = t('config-account-connections-for', { name: title });
  return <SettingsModal title={heading} t={t} onClose={onClose} headingRef={headingFocus}>
    {!peer && <AccountOperationFeedback {...{ actions, t, label }} />}
    <ConnectionTable title={heading} {...{ family, status, actions, t, label, locale }}
      onConfirm={(command, name, id, generation) => { actions.reset(); setPeer({ command, name, id, generation }); }} />
    {peer && <OperationDialog command={peer.command} target={peer.name} family={family} actions={actions}
      changed={!status.connections.some(([id, row]) => id === peer.id && (row.connection_generation ?? row.generation) === peer.generation)}
      confirmation onClose={() => setPeer(null)} returnFocusFallback={headingFocus} t={t} label={label} />}
  </SettingsModal>;
}
