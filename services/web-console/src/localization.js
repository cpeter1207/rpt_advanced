import { FluentBundle, FluentResource } from "@fluent/bundle";

function matches(scope, profile, pointer) {
  if (scope === "*") return true;
  const [expectedProfile, path] = scope.split("#", 2);
  if (expectedProfile !== profile) return false;
  if (path === undefined) return true;
  const actual = (pointer ?? "").split("/");
  const expected = path.split("/");
  return actual.length === expected.length
    && expected.every((segment, index) => segment === "*" || segment === actual[index]);
}

export function selectLocale(preferences, catalogs) {
  for (const preference of preferences) {
    const tag = new Intl.Locale(preference).baseName.split("-");
    while (tag.length) {
      const locale = tag.join("-");
      if (catalogs.has(locale)) return locale;
      tag.pop();
    }
  }
  return "en-US";
}

/** Combine the console's discovered Fluent modules with the generated English catalog. */
export function consoleLocalization(sources, preferences, mapping) {
  const byLocale = new Map();
  for (const [path, source] of Object.entries(sources)) {
    const tag = path.split("/").at(-1).slice(0, -4);
    byLocale.set(tag, [...(byLocale.get(tag) ?? []), source]);
  }
  const locale = selectLocale(preferences, byLocale);
  return { locale, ...createLocalization({
    locale,
    catalog: [mapping.catalog, ...byLocale.get("en-US")].join("\n"),
    localized: locale === "en-US" ? undefined : byLocale.get(locale)?.join("\n"),
    entries: mapping.entries,
  }) };
}

/** Resolve Fluent UI copy separately from protocol values and operator-authored text. */
export function createLocalization({ locale = "en-US", catalog, localized, entries }) {
  const english = new FluentBundle("en-US");
  english.addResource(new FluentResource(catalog));
  const preferred = new FluentBundle(locale);
  if (localized) preferred.addResource(new FluentResource(localized));

  function t(id, args) {
    for (const bundle of [preferred, english]) {
      const pattern = bundle.getMessage(id)?.value;
      if (!pattern) continue;
      const errors = [];
      const result = bundle.formatPattern(pattern, args, errors);
      if (errors.length === 0) return result;
    }
    return id;
  }

  const indexed = new Map();
  for (const entry of entries) {
    const key = entry[2];
    const group = indexed.get(key) ?? [];
    group.push(entry);
    indexed.set(key, group);
  }

  function label({ profile, pointer, key, value }) {
    if (key === "codec" && typeof value === "string") {
      const rate = /^slin@([1-9][0-9]{0,4})$/.exec(value);
      if (rate) return t("status-codec-slin-rate", { rate: Number(rate[1]) });
    }
    const candidates = [...(indexed.get(key) ?? []), ...(key === "*" ? [] : indexed.get("*") ?? [])];
    const found = value !== undefined
      ? candidates.find(([kind, scope, , option]) => kind === "option" && scope !== "*" && option === String(value) && matches(scope, profile, pointer))
        ?? candidates.find(([kind, scope, , option]) => kind === "option" && scope === "*" && option === String(value))
      : candidates.find(([kind, scope]) => kind === "override" && matches(scope, profile, pointer))
        ?? candidates.find(([kind]) => kind === "field");
    return found && t(found[4]);
  }

  return { t, label };
}
