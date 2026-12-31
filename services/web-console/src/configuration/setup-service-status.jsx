import { useRead } from './resource.jsx';

async function registrationLabel(api, task, saved, signal) {
  const { href, id } = saved;
  if (!href && !id) return;
  try {
    const collection = await api.get(task.href, { signal });
    const members = collection.body.configuration?.members;
    if (id && Array.isArray(members) && !members.includes(id)) return;
    const items = api.links(collection, 'item');
    if (href && !items.includes(href)) return;
    const candidates = await Promise.all((href ? [href] : items).map(item => api.get(item, { signal })));
    const account = candidates.find(candidate => !id || candidate.body.id === id);
    if (!account) return;
    const result = await api.follow(account, 'rpt:status', { signal });
    const status = result?.body.status?.registration;
    if (!status || status.available === false || status.fresh === false) return;
    if (status.registered === true) return 'status-registered';
    if (['pending', 'registering', 'starting', 'retry', 'retrying'].includes(status.state)) {
      return 'config-setup-service-registration-pending';
    }
    if (status.registered === false) return 'status-not-registered';
  } catch {
    // An unavailable status view does not change a successful account save.
  }
}

export function SetupServiceStatus({ api, t, tasks, accepted }) {
  const result = useRead(async signal => Promise.all(tasks.filter(task => accepted[task.key]).map(async task => ({
    key: task.key,
    label: await registrationLabel(api, task, accepted[task.key], signal),
  }))), [api, tasks, accepted]);
  return <ul aria-live="polite" aria-busy={!result.data}>
    {tasks.filter(task => accepted[task.key]).map(task => <li key={task.key}>
      {t('config-setup-service-' + task.key)}{' · '}
      <span>{t(result.data?.find(item => item.key === task.key)?.label ??
        (accepted[task.key].state === 'saved' ? 'config-setup-service-saved' : 'config-setup-service-configured'))}</span>
    </li>)}
  </ul>;
}
