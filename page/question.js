// Asks our owner before doing something important.

import { find, make, show } from "./draw.js";
import { leaveOutStrangers, showPlaces } from "./where.js";

const dialog = find("question");

/** Shows again what depends on how things are now, if there is something like this. */
let showAgain = () => {};

/** To be called every second, because the dialog may be open for a while. */
export function refreshQuestion(status) {
  showAgain(status);
}

// The key Enter, after writing something, means yes.
find("question-answer").onsubmit = (event) => {
  event.preventDefault();
  find("question-yes").click();
};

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

/** Returns whether our owner agrees. They can fill in these parts of the dialog before. */
export async function askWith(question, ...parts) {
  show(find("question-answer"), ...parts);
  const agrees = await askOwner(question);
  show(find("question-answer"));
  return agrees;
}

/**
 * Asks our owner to write something else in place of `before`. Returns what they wrote, or
 * nothing if they do not agree.
 */
export async function askForText(before, question) {
  const field = make("input", {
    value: before, "aria-labelledby": "question-title", autocomplete: "off", spellcheck: "false",
  });
  const answer = askWith(question, field);
  field.select();
  return (await answer) ? field.value : undefined;
}

/**
 * Asks our owner, and lets them change the machines chosen for a job. Returns those that may
 * work on it from now on, or nothing if our owner does not agree.
 */
export async function askForMachines(status, job, question) {
  let machines = job.only_on.map(({ fingerprint }) => fingerprint);
  const choose = (picked) => {
    machines = picked;
    dispatchEvent(new Event("refresh"));
  };
  showAgain = (current) => {
    machines = leaveOutStrangers(current, machines);
    showPlaces(find("question-answer"), current, {
      job: { job: job.number }, isWhole: job.units_per_round === 1, chosen: machines, choose,
    });
  };
  const answer = askOwner(question);
  showAgain(status);
  const agrees = await answer;
  showAgain = () => {};
  show(find("question-answer"));
  return agrees ? machines : undefined;
}
