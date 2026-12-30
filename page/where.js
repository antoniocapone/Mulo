// Lets our owner choose where a job goes.
//
// Machines are told apart by their fingerprints, because their names may be the same. If none
// is chosen, Mulo chooses. The cards say what each machine could do, which only the machines
// themselves know. So this may take a moment, and the cards are there before.

import { make, show } from "./draw.js";
import { ask, askAgainAfter } from "./node.js";
import { describeMachine } from "./statistics.js";

/** What the node has said last about the machines, and for which job. */
let latest = {};
const askNowAndThen = askAgainAfter(3000);

/** This machine, and those that our owner trusts. */
function machinesIn(status) {
  return [status, ...status.peers.filter((peer) => peer.is_trusted)];
}

/** Our owner may have stopped trusting some of the machines chosen before. */
export function leaveOutStrangers(status, chosen) {
  const known = machinesIn(status).map(({ fingerprint }) => fingerprint);
  return chosen.filter((fingerprint) => known.includes(fingerprint));
}

/**
 * Shows a card for each machine in an element of the page, and one to let Mulo choose. `job`
 * is either `{ path, units }` or `{ job }`, with its number. If it is whole, one machine at a
 * time works on it. After a click, `choose` gets the machines that are chosen from now on.
 */
export function showPlaces(element, status, { job, isWhole, chosen, choose }) {
  const subject = JSON.stringify(job);
  // There may be cards for another job elsewhere in the page, but nobody sees them now.
  if (element.checkVisibility()) askNowAndThen(subject, () => askAbout(job, subject));
  const { machines = [], choice, notes = [], trouble } = latest.subject === subject ? latest : {};

  const cardOf = (machine) => {
    const { name, fingerprint } = machine;
    const title = machine === status ? `${name} (this one)` : name;
    const words = machines.find((candidate) => candidate.fingerprint === fingerprint)?.words;
    // For a whole job, our owner usually wants a single machine.
    const onclick = ({ ctrlKey }) =>
      choose(isWhole && !ctrlKey ? [fingerprint] : addOrRemove(fingerprint, chosen));
    const isChosen = chosen.includes(fingerprint);
    return card(title, words, isChosen, onclick, ...describeMachine(machine));
  };
  const cards = [
    card("Mulo chooses", describeChoice(machines, choice), !chosen.length, () => choose([])),
    // Always in the same order, so that none moves while our owner is about to press it.
    ...machinesIn(status).map(cardOf),
  ];
  const advice = isWhole
    ? "Hold Ctrl to choose more than one. Then it goes to the one where it ends first."
    : "You can choose more than one. Then its units go only to those.";
  show(element,
    make("div", { class: "places", role: "group", "aria-label": "Where the job may run" },
      ...cards),
    ...[advice, ...notes].map((text) => make("p", { class: "hint" }, text)),
    ...(trouble ? [make("p", { class: "hint bad" }, trouble)] : []));
}

async function askAbout(job, subject) {
  // What is wrong with the job matters only here.
  const answer = await ask("/candidates", job).catch((error) => ({ trouble: error.message }));
  latest = { ...answer, subject };
  dispatchEvent(new Event("refresh"));
}

function addOrRemove(fingerprint, chosen) {
  const others = chosen.filter((other) => other !== fingerprint);
  return chosen.includes(fingerprint) ? others : [...others, fingerprint];
}

/** Until the machines have answered, there are no words. */
function card(title, words, isChosen, onclick, ...description) {
  return make("button", { type: "button", "aria-pressed": isChosen, onclick },
    make("b", {}, title),
    make("span", { class: "words description" }, words ?? "…"),
    ...description);
}

/** What happens if our owner chooses no machine. */
function describeChoice(machines, choice) {
  if (!machines.length) return undefined;
  const chosen = machines.find(({ fingerprint }) => fingerprint === choice);
  if (chosen) return `now this is ${chosen.name}`;
  // Those that work on a job that is split are never only one.
  const canAnyone = machines.some((machine) => machine.can_run_it);
  return canAnyone ? "all those that can run it"
    : "none of them can run it now, so it waits until one can";
}
