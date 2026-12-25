// Lets our owner choose which machines may work on a job.
//
// Machines are told apart by their fingerprints, because their names may be the
// same. If none is chosen, any of them may work on the job.

import { make } from "./draw.js";

/** This machine, and those that our owner trusts. */
function machinesIn(status) {
  return [status, ...status.peers.filter((peer) => peer.is_trusted)];
}

/** Our owner may have stopped trusting some of the machines chosen before. */
export function leaveOutStrangers(status, chosen) {
  const known = machinesIn(status).map(({ fingerprint }) => fingerprint);
  return chosen.filter((fingerprint) => known.includes(fingerprint));
}

/** A button for each machine. After a click, `choose` gets those chosen from now on. */
export function machineButtons(status, chosen, choose) {
  const option = (text, isChosen, chosenNext) => make("button",
    { type: "button", "aria-pressed": isChosen, onclick: () => choose(chosenNext) }, text);
  const machine = (one) => {
    const { fingerprint } = one;
    const others = chosen.filter((other) => other !== fingerprint);
    const isChosen = chosen.includes(fingerprint);
    return option(describe(one), isChosen, isChosen ? others : [...others, fingerprint]);
  };
  return make("div", { class: "options", role: "group", "aria-label": "Where the job may run" },
    option("Any machine", chosen.length === 0, []),
    ...machinesIn(status).map(machine));
}

/** Only the others have a state. */
function describe({ name, state }) {
  if (!state) return `${name} (this one)`;
  if (state.is !== "connected") return `${name} (not ready)`;
  return state.until ? `${name} (until ${state.until})` : name;
}
