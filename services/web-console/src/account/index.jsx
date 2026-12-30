import { useEffect, useId, useRef, useState } from 'react';
import { Feedback, useRead } from '../configuration/resource.jsx';
import { HalError } from '../hal/client.js';
import { replaceCurrent } from '../navigation.js';
import { AccessProfiles } from './profiles.jsx';
import { accessCapability, accessMembers } from './service.js';

const users = {
  relation: 'rpt:access-users',
  title: 'access-users',
  name: 'username',
  field: 'access-username',
  add: 'access-add-user',
  remove: 'access-remove-user',
  empty: 'access-no-users',
};

const keys = {
  relation: 'rpt:api-keys',
  title: 'access-api-keys',
  name: 'name',
  field: 'access-key-name',
  add: 'access-create-key',
  remove: 'access-revoke-key',
  empty: 'access-no-keys',
};

function AccessDialog({ action, api, entry, collection, family, t, onClose, onChanged }) {
  const dialog = useRef(null);
  const heading = useId();
  const titleRef = useRef(null);
  const [error, setError] = useState();
  const [sending, setSending] = useState(false);
  const [secret, setSecret] = useState();
  const { method, name, target, title } = action;
  const creating = method === 'POST';
  const changesPassword = family === users && method !== 'DELETE';
  useEffect(() => {
    dialog.current.showModal();
  }, []);
  useEffect(() => {
    if (secret) titleRef.current?.focus();
  }, [secret]);

  async function submit(event) {
    event.preventDefault();
    if (sending) return;
    setSending(true);
    setError(undefined);
    const form = event.currentTarget;
    const fields = new FormData(form);
    const body = method === 'DELETE' ? undefined : {
      ...(creating && { [family.name]: fields.get(family.name).trim() }),
      ...(changesPassword && { password: fields.get('password') }),
    };
    if (changesPassword) form.elements.password.value = '';
    try {
      const result = await api.write(entry, target ?? collection.url, method, { body });
      if (creating && family === keys) {
        if (typeof result.body?.token !== 'string') throw new HalError('invalid_response');
        setSecret(result.body.token);
      } else {
        dialog.current.close();
      }
      onChanged(method);
    } catch (failure) {
      setError(failure);
    } finally {
      setSending(false);
    }
  }

  return <dialog ref={dialog} aria-labelledby={heading} onClose={onClose}
    onCancel={event => { if (sending) event.preventDefault(); }}>
    <h2 ref={titleRef} id={heading} tabIndex={-1}>{t(secret ? 'access-key-created' : title)}</h2>
    {secret ? <>
      <p>{t('access-copy-key')}</p>
      <label>{t('access-key-value')}<textarea readOnly value={secret} rows={3} /></label>
      <button type="button" onClick={() => dialog.current.close()}>{t('access-done')}</button>
    </> : <form onSubmit={submit}>
      {name && <p>{name}</p>}
      {method === 'DELETE' && <p>{t(family === users ? 'access-remove-user-info' : 'access-revoke-key-info')}</p>}
      {creating && <label>{t(family.field)}
        <input name={family.name} required minLength={1} maxLength={family === users ? 32 : 80}
          autoComplete={family === users ? 'username' : 'off'}
          pattern={family === users ? '[a-z_][a-z0-9_\\-]{0,31}' : '.*\\S.*'} />
      </label>}
      {changesPassword && <label>{t('access-password')}
        <input name="password" type="password" required autoComplete="new-password" />
      </label>}
      <Feedback error={error} t={t} />
      <button type="submit" disabled={sending}>{t(title)}</button>
      <button type="button" disabled={sending} onClick={() => dialog.current.close()}>{t('access-cancel')}</button>
    </form>}
  </dialog>;
}

function AccessCollection({ api, entry, family, t }) {
  const [version, setVersion] = useState(0);
  const add = useRef(null);
  const nextDialog = useRef(0);
  const [action, setAction] = useState();
  const result = useRead(signal => api.follow(entry, family.relation, { signal }), [api, entry, family, version]);
  // Keep the active dialog rendered while the public roster is refreshed.
  const collection = result.data ?? action?.collection;
  const members = collection ? accessMembers(api, collection, family.name) : [];
  const mayCreate = accessCapability(entry, family === users ? 'account_lifecycle' : 'issue_api_keys');
  const open = (method, title, member) => setAction({ id: ++nextDialog.current, collection, method, title, ...member });
  return <section>
    <h2>{t(family.title)}</h2>
    {!collection && (result.error ? <Feedback error={result.error} t={t} /> : <p>{t('access-loading')}</p>)}
    {collection && <>
      {mayCreate && <button ref={add} type="button" onClick={() => open('POST', family.add)}>{t(family.add)}</button>}
      {members.length === 0 ? <p>{t(family.empty)}</p> : <table>
        <thead><tr><th scope="col">{t(family.field)}</th><th scope="col">{t('access-actions')}</th></tr></thead>
        <tbody>{members.map(member => <tr key={member.target}>
          <th scope="row">{member.name}</th>
          <td>{family === users && !member.managed ? t('access-protected') : <>
            {family === users && <button type="button" onClick={() => open('PUT', 'access-reset-password', member)}>
              {t('access-reset-password')}
            </button>}
            {(family === keys || mayCreate) && <button type="button" onClick={() => open('DELETE', family.remove, member)}>{t(family.remove)}</button>}
          </>}</td>
        </tr>)}</tbody>
      </table>}
    </>}
    {action && <AccessDialog key={action.id} action={action} api={api} entry={entry} collection={action.collection}
      family={family} t={t} onChanged={method => {
        setVersion(value => value + 1);
        if (method === 'DELETE') add.current?.focus();
      }} onClose={() => setAction(current => replaceCurrent(current, action, undefined))} />}
  </section>;
}

export function Accounts({ api, entry, view, portResources, t }) {
  const familyKey = { roles: 'role', 'user-groups': 'group' }[view];
  if (familyKey) return <AccessProfiles familyKey={familyKey} api={api} entry={entry} portResources={portResources} t={t} />;
  const profiles = api.links(entry, 'rpt:access-roles').length && api.links(entry, 'rpt:access-role-groups').length;
  return <>
    {api.links(entry, 'rpt:access-users').length > 0 && (profiles
      ? <AccessProfiles familyKey='user' api={api} entry={entry} portResources={portResources} t={t} />
      : <AccessCollection api={api} entry={entry} family={users} t={t} />)}
    {api.links(entry, 'rpt:api-keys').length > 0 && <AccessCollection api={api} entry={entry} family={keys} t={t} />}
  </>;
}
