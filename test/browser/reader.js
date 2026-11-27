import { virtual } from "@guidepup/virtual-screen-reader/browser.js";

async function readNext(container, command) {
  await virtual.start({ container });
  try {
    await virtual.perform(command);
    return await virtual.lastSpokenPhrase();
  } finally {
    await virtual.stop();
  }
}

export function readConsole() {
  return readNext(document.body, virtual.commands.moveToNextHeadingLevel1);
}

export function readErrorLink(summary) {
  return readNext(summary, virtual.commands.moveToNextLink);
}
