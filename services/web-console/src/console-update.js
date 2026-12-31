// A package upgrade replaces the hashed chunks even for an already open tab.
const bundle = 'script[type="module"][src*="/assets/"]';
const current = document.querySelector(bundle)?.src;
let checking;
export function checkConsoleUpdate() {
  if (!current || document.hidden) return;
  checking ??= fetch('/', { cache: 'no-store' }).then(async response => {
    if (!response.ok) return;
    const index = new DOMParser().parseFromString(await response.text(), 'text/html');
    const next = index.querySelector(bundle)?.getAttribute('src');
    if (next && new URL(next, location.origin).href !== current) location.reload();
  }).catch(() => {
    // The web server can be restarting. Retry on the next focus or interval.
  }).finally(() => { checking = undefined; });
  return checking;
}
window.addEventListener('vite:preloadError', checkConsoleUpdate);
window.addEventListener('focus', checkConsoleUpdate);
setInterval(checkConsoleUpdate, 60000);
