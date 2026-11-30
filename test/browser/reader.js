import { virtual } from "@guidepup/virtual-screen-reader/browser.js";

async function readWith(container, read) {
  await virtual.start({ container });
  try {
    return await read();
  } finally {
    await virtual.stop();
  }
}

function readNext(container, command) {
  return readWith(container, async () => {
    await virtual.perform(command);
    return virtual.lastSpokenPhrase();
  });
}

export function readConsole() {
  // Guidepup's level-only shortcut also matches list items at the same level.
  return readNext(document.body, virtual.commands.moveToNextHeading);
}

export function readErrorLink(summary) {
  return readNext(summary, virtual.commands.moveToNextLink);
}

export function readStructure(container) {
  return readWith(container, async () => {
    const first = virtual.activeNode;
    const opening = await virtual.lastSpokenPhrase();
    // Stop when the reader wraps to its opening announcement.
    do {
      await virtual.next();
    } while (virtual.activeNode !== first || await virtual.lastSpokenPhrase() !== opening);
    return (await virtual.spokenPhraseLog()).slice(0, -1);
  });
}
