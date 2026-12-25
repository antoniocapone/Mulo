// Asks our owner before doing something important.

import { find } from "./draw.js";

const dialog = find("question");

/** Returns whether our owner agrees. The code is something to compare. */
export function askOwner({ title, text, code = "", yes }) {
  find("question-title").textContent = title;
  find("question-text").textContent = text;
  find("question-code").textContent = code;
  find("question-yes").textContent = yes;
  // Without this, closing the dialog would repeat the previous answer.
  dialog.returnValue = "no";
  dialog.showModal();
  return new Promise((answer) => {
    dialog.onclose = () => answer(dialog.returnValue === "yes");
  });
}
