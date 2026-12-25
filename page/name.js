// What others call this machine. Our owner can choose another name.

import { find } from "./draw.js";
import { command } from "./node.js";
import { askForText } from "./question.js";

find("rename").onclick = async () => {
  const name = await askForText(find("own-name").textContent, {
    title: "What should others call this machine?",
    text: "Those that trust it see the new name at once, or when they are back.",
    yes: "Rename",
  });
  if (name !== undefined) await command({ Rename: { name } });
};

export function showName({ name, fingerprint }) {
  find("own-name").textContent = name;
  find("own-code").textContent = fingerprint;
}
