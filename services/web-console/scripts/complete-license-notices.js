import { readFileSync, writeFileSync } from "node:fs";
import process from "node:process";

const root = new URL("../", import.meta.url);
const read = name => readFileSync(new URL(name, root), "utf8").trim();
const provenance = process.env.RPT_CONSOLE_SOURCE_URL;
const source = provenance && new URL(provenance);
if (source && (source.protocol !== "https:" || source.username || source.password)) {
  throw new Error("The corresponding source URL must be an HTTPS release asset without credentials");
}

const notices = [
  "# RPT Advanced Console license",
  "Copyright 2026 Chris Peterson and RPT Advanced contributors.",
  "The console source is licensed under the GNU General Public License version 2 or later. The browser bundle combines it with Apache-2.0 material and is distributed under GNU GPL version 3.",
  source ? "[Download the corresponding source](" + source.href + ")."
    : "The matching console release includes its corresponding source package and build instructions.",
  "## GNU General Public License version 3",
  read("COPYING-GPL-3"),
  "## Apache License for @fluent/bundle",
  read("LICENSES/Apache-2.0.txt"),
  "## @fluent/bundle upstream notices",
  read("LICENSES/fluent-bundle-NOTICE.txt"),
  read("dist/licenses.md"),
];
writeFileSync(new URL("dist/licenses.md", root), notices.join("\n\n") + "\n");
