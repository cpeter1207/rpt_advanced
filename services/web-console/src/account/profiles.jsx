import { ControlIcon } from "../icons.jsx";

import { useId, useRef, useState } from 'react';
import { describePort } from '../navigation.js';
import { ActionMenu } from '../configuration/action-menu.jsx';
import { SettingsModal } from '../configuration/modal.jsx';
import { Feedback, useRead } from '../configuration/resource.jsx';
import { strongValidator } from '../hal/client.js';
import { accessCapability, accessChanges, maskedPin } from './service.js';

const families = [
  { key: 'user', relation: 'rpt:access-users', label: 'access-users', name: 'username' },
  { key: 'role', relation: 'rpt:access-roles', label: 'access-roles', name: 'name' },
  { key: 'group', relation: 'rpt:access-role-groups', label: 'access-user-groups', name: 'name' },
];
const sitePermissions = ['ssh', 'sudo', 'web_console', 'account_administration', 'site_administration', 'voice_messaging'];
const extraSitePermissions = ['account_lifecycle', 'port_management', 'system_administration'];
const delegatedSystemPermissions = new Set(['sudo', 'system_administration']);
const portPermissions = ['port_configuration', 'link_control', 'radio_listen', 'radio_ptt', 'radio_dtmf', 'announcement_management'];

function rows(api, collection, family) {
  const items = collection?.body._embedded?.items ?? [];
  return items.flatMap(item => {
    const href = api.links({ body: item, url: collection.url }, 'self')[0];
    return href && typeof item?.[family.name] === 'string' ? [{ item, href }] : [];
  });
}

function Choices({ name, options }) {
  return options.map(choice => <label key={choice.value}>
    <input type="checkbox" name={name} value={choice.value} defaultChecked={choice.checked} disabled={choice.disabled} />
    {choice.label}
  </label>);
}

const assignmentLabels = {
  roles: ['access-roles', 'access-no-roles-to-assign'],
  role_groups: ['access-user-groups', 'access-no-user-groups-to-assign'],
  users: ['access-group-users', 'access-no-users-to-assign'],
};

function Assignments({ name, available, selected, t }) {
  const [label, empty] = assignmentLabels[name];
  const options = available.flatMap(({ item }) => {
    const id = name === 'users' ? item.account_id : item.id;
    const label = name === 'users' ? item.username : item.name;
    return typeof id === 'string' && id ? [{ value: id, label, checked: selected?.includes(id) }] : [];
  });
  return <fieldset>
    <legend>{t(label)}</legend>
    {options.length ? <Choices name={name} options={options} /> : <p>{t(empty)}</p>}
  </fieldset>;
}

function Grants({ value, ports, entry, t }) {
  const choices = (permissions, port) => permissions.map(permission => ({
    value: JSON.stringify(port ? { permission, port } : { permission }),
    label: t('access-grant-' + permission),
    disabled: delegatedSystemPermissions.has(permission) && !accessCapability(entry, 'system_administration'),
    checked: value?.some(grant => grant.permission === permission && (grant.port ?? undefined) === port),
  }));
  const extras = entry.body.permissions === undefined ? [] : extraSitePermissions;
  return <>
    <fieldset>
      <legend>{t('access-site-permissions')}</legend>
      <Choices name="grant" options={choices([...sitePermissions, ...extras, ...portPermissions], undefined)} />
    </fieldset>
    {ports.map(port => <fieldset key={port.body.id}>
      <legend>{describePort(port).name ?? t('console-unnamed-port')}</legend>
      <Choices name="grant" options={choices(portPermissions, port.body.id)} />
    </fieldset>)}
  </>;
}

function ProfileFields({ family, creating, value, catalog, ports, entry, t }) {
  const [designated, setDesignated] = useState(Array.isArray(value.mailbox?.announcement_ports));
  if (family.key === 'role') return <Grants value={value.grants} ports={ports} entry={entry} t={t} />;
  return <>
    <Assignments name="roles" available={catalog.role} selected={value.roles} t={t} />
    {family.key === 'group' && <Assignments name="users" available={catalog.user} selected={value.users} t={t} />}
    {family.key === 'user' && <>
      <Assignments name="role_groups" available={catalog.group} selected={value.role_groups} t={t} />
      <label><input type="checkbox" name="enabled" defaultChecked={value.enabled ?? true} />{t('access-account-enabled')}</label>
      <label>{t('access-password')}<input name="password" type="password" autoComplete="new-password" required={creating} /></label>
      <fieldset>
        <legend>{t('access-mailbox')}</legend>
        <label>{t('access-mailbox-number')}<input name="number" inputMode="numeric" pattern="[0-9]+" maxLength={32} defaultValue={value.mailbox?.number} /></label>
        <label>{t('access-mailbox-callsign')}<input name="callsign" maxLength={16} defaultValue={value.mailbox?.callsign} /></label>
        <label>{t('access-mailbox-pin')}<input name="pin" type="password" inputMode="numeric" autoComplete="new-password"
          defaultValue={value.mailbox?.pin_configured ? maskedPin : ''} /></label>
        <label><input type="checkbox" name="designated" checked={designated}
          onChange={event => setDesignated(event.target.checked)} />{t('access-mailbox-designated')}</label>
        {designated && <fieldset>
          <legend>{t('access-mailbox-announcement-ports')}</legend>
          <Choices name="announcement_ports" options={ports.map(port => ({ value: port.body.id,
            label: describePort(port).name ?? t('console-unnamed-port'),
            checked: value.mailbox?.announcement_ports?.includes(port.body.id),
          }))} />
        </fieldset>}
      </fieldset>
    </>}
  </>;
}

function ProfileEditor({ action, catalog, ports, api, entry, finish, close, t }) {
  const { family, record, collection, remove } = action;
  const creating = !record;
  // The roster embeds the complete member with a validator for its own URL.
  // Use that revision for the draft and let conditional writes reject a stale copy.
  const embedded = strongValidator.test(record?.item.etag ?? '') ? record.item : undefined;
  const current = useRead(signal => record && !embedded ? api.get(record.href, { signal }) : undefined,
    [api, record, embedded]);
  const [error, setError] = useState();
  const [busy, setBusy] = useState(false);
  const value = embedded ?? current.data?.body ?? {};
  const etag = embedded?.etag ?? current.data?.etag;
  const ready = creating || embedded || current.data;
  const title = remove ? 'access-remove-profile' : (creating ? 'access-add-' + family.key : 'access-edit-profile');

  async function submit(event) {
    event.preventDefault();
    if (busy) return;
    const form = new FormData(event.currentTarget);
    const name = String(form.get(family.name) ?? '').trim();
    const number = String(form.get('number') ?? '').trim();
    const callsign = String(form.get('callsign') ?? '').trim();
    const firstName = String(form.get('first_name') ?? '').trim();
    const changes = remove ? undefined : {
      ...(creating || family.key !== 'user' ? { [family.name]: name } : {}),
      ...(family.key === 'role' ? { grants: [
        ...form.getAll('grant').map(item => JSON.parse(item)),
        ...(!accessCapability(entry, 'system_administration')
          ? (value.grants ?? []).filter(grant => delegatedSystemPermissions.has(grant.permission))
          : []),
      ] } : { roles: form.getAll('roles') }),
      ...(family.key === 'group' && { users: form.getAll('users') }),
      ...(family.key === 'user' && { role_groups: form.getAll('role_groups'), enabled: form.has('enabled'),
        ...((firstName || value.first_name) && { first_name: firstName }),
        ...(number ? { mailbox: { number, callsign,
          ...(form.has('designated') && { announcement_ports: form.getAll('announcement_ports') }),
        } } : value.mailbox ? { mailbox: null } : {}),
      }),
    };
    const input = changes && family.key === 'user'
      ? accessChanges(changes, { password: form.get('password'), pin: form.get('pin') }) : changes;
    const body = creating || remove ? input : Object.entries(input).map(([name, value]) => ({
      op: 'add', path: '/' + name, value,
    }));
    setBusy(true);
    setError(undefined);
    try {
      await api.write(entry, record?.href ?? collection.url, remove ? 'DELETE' : creating ? 'POST' : 'PATCH',
        { body, etag });
      finish();
    } catch (failure) {
      setError(failure);
      setBusy(false);
    }
  }

  return <SettingsModal title={t(title)} t={t} onClose={() => { if (!busy) close(); }} showClose={false}>
    {!ready && (current.error ? <Feedback error={current.error} t={t} /> : <p>{t('access-loading')}</p>)}
    {ready && <form onSubmit={submit}>
      {remove ? <>
        <p>{record.item[family.name]}</p>
        {family.key === 'user' && <p>{t('access-remove-user-info')}</p>}
      </> : <>
        <label>{t(family.key === 'user' ? 'access-username' : 'access-key-name')}
          <input name={family.name} required readOnly={!creating && family.key === 'user'} maxLength={family.key === 'user' ? 32 : 80}
            autoComplete={family.key === 'user' ? 'username' : 'off'}
            pattern={family.key === 'user' ? '[a-z_][a-z0-9_\\-]{0,31}' : undefined}
            defaultValue={value[family.name]} />
        </label>
        {family.key === 'user' && <label>{t('access-first-name')}
          <input name="first_name" autoComplete="given-name" maxLength={64} defaultValue={value.first_name} />
        </label>}
        <ProfileFields family={family} creating={creating} value={value} catalog={catalog} ports={ports} entry={entry} t={t} />
      </>}
      <Feedback error={error} t={t} />
      <button type="submit" disabled={busy}><ControlIcon name={remove ? 'remove' : 'save'} />{t(remove ? 'access-remove-profile' : 'config-saved-submit')}</button>
      <button type="button" disabled={busy} onClick={close}>{t(remove ? 'access-cancel' : 'config-dialog-discard')}</button>
    </form>}
    {!ready && <button type="button" onClick={close}>{t('access-cancel')}</button>}
  </SettingsModal>;
}

function ProfileTable({ family, collection, members, open, t, canChangeMembership }) {
  const add = useRef(null);
  const heading = useId();
  const makeAction = (record, remove) => open({ family, collection, record, remove, restore: add.current });
  return <section>
    <h2 id={heading}>{t(family.label)}</h2>
    {canChangeMembership && <button type="button" ref={add} onClick={() => makeAction()}><ControlIcon name="add" />{t('access-add-' + family.key)}</button>}
    <table aria-labelledby={heading}>
      <thead><tr>
        <th scope="col">{t(family.key === 'user' ? 'access-username' : 'access-key-name')}</th>
        {family.key === 'user' && <>
          <th scope="col">{t('access-first-name')}</th>
          <th scope="col">{t('access-mailbox')}</th>
        </>}
        <th scope="col">{t('access-actions')}</th>
      </tr></thead>
      <tbody>{members.map(record => {
        const { item, href } = record;
        const name = item[family.name];
        const remove = canChangeMembership && (family.key !== 'user' || item.managed && members.length > 1);
        return <tr key={href}>
          <th scope="row">{name}</th>
          {family.key === 'user' && <>
            <td>{item.first_name || '—'}</td>
            <td>{item.mailbox?.number ?? t('access-no-mailbox')}</td>
          </>}
          <td><ActionMenu t={t} name={name} title={t('access-profile-actions', { name })} items={[
            { key: 'edit', label: t('access-edit-profile'), dialog: true, activate: () => makeAction(record) },
            ...(remove ? [{ key: 'remove', label: t('access-remove-profile'), dialog: true,
              activate: () => makeAction(record, true) }] : []),
          ]} /></td>
        </tr>;
      })}</tbody>
    </table>
  </section>;
}

export function AccessProfiles({ api, entry, familyKey, portResources, t }) {
  const [version, setVersion] = useState(0);
  const [action, setAction] = useState();
  const family = families.find(family => family.key === familyKey);
  const result = useRead(async signal => {
    const needed = familyKey === 'role' ? [family] : families;
    return Object.fromEntries(await Promise.all(needed.map(async profile =>
      [profile.key, await api.follow(entry, profile.relation, { signal })])));
  }, [api, entry, version, family, familyKey]);
  const collections = result.data ?? action?.collections;
  const collection = collections?.[familyKey];
  if (!collection) return result.error ? <Feedback error={result.error} t={t} /> : <p>{t('access-loading')}</p>;
  const catalog = Object.fromEntries(families.map(profile =>
    [profile.key, rows(api, collections[profile.key], profile)]));
  return <>
    <ProfileTable family={family} collection={collection} members={catalog[familyKey]}
      canChangeMembership={familyKey !== 'user' || accessCapability(entry, 'account_lifecycle')}
      open={next => setAction({ ...next, collections })} t={t} />
    {action && <ProfileEditor action={action} catalog={catalog} ports={portResources} api={api} entry={entry} t={t}
      close={() => setAction(undefined)} finish={() => {
        if (action.remove) action.restore?.focus();
        setAction(undefined);
        setVersion(value => value + 1);
      }} />}
  </>;
}
