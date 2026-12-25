// Asks our owner before doing something important.

import { find, show } from "./draw.js";
import { leaveOutStrangers, machineButtons } from "./where.js";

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

/**
 * Asks our owner, and lets them change the machines chosen for a job. Returns those that may
 * work on it from now on, or nothing if our owner does not agree.
 */
export async function askForMachines(status, chosen, question) {
  let machines = leaveOutStrangers(status, chosen);
  const pick = (picked) => {
    machines = picked;
    show(find("question-machines"), machineButtons(status, machines, pick));
  };
  pick(machines);
  const agrees = await askOwner(question);
  show(find("question-machines"));
  return agrees ? machines : undefined;
}
