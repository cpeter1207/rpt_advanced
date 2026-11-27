const csrfCookie = "__Host-rpt-csrf=";

/** Read the dedicated CSRF cookie. Authentication cookies remain opaque. */
export function browserCsrfToken(cookies, bootstrap) {
  const matches = cookies.split(";").map((value) => value.trim())
    .filter((value) => value.startsWith(csrfCookie));
  if (matches.length === 0) return bootstrap;
  if (matches.length !== 1) return undefined;
  const token = matches[0].slice(csrfCookie.length);
  return /^[0-9a-f]{32}$/.test(token) ? token : undefined;
}

/** Resolve account endpoints on the console origin and retain a local return path. */
export function accountLink(raw, base, currentView = false) {
  if (!raw) return undefined;
  try {
    const current = new URL(base);
    const target = new URL(raw, current);
    if (target.origin !== current.origin || target.username || target.password) return undefined;
    if (currentView && !target.searchParams.has("rd")) {
      const safePath = /^\/(?!\/)[a-z0-9/_\-.]*$/i.test(current.pathname);
      target.searchParams.set("rd", safePath ? current.pathname + current.search : "/");
    }
    return target.href;
  } catch {
    return undefined;
  }
}
