import { virtual } from "@guidepup/virtual-screen-reader/browser.js";

export async function readConsole() {
  await virtual.start({ container: document.body });
  try {
    await virtual.perform(virtual.commands.moveToNextHeadingLevel1);
    return await virtual.lastSpokenPhrase();
  } finally {
    await virtual.stop();
  }
}
