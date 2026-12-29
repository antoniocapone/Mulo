// How fast files could travel to the other machines, when our owner asks.

import { find, make, show } from "./draw.js";
import { ask } from "./node.js";

const start = find("test-lines");

/** Without another machine there is nothing to test. */
export function offerTheTest({ peers }) {
  start.hidden = !peers.some(({ state }) => ["connected", "resting"].includes(state.is));
}

start.onclick = async () => {
  start.disabled = true;
  start.textContent = "Testing one machine after the other…";
  try {
    show(find("lines"), ...(await ask("/lines")).map(rowOf));
    find("lines").hidden = false;
  } finally {
    start.disabled = false;
    start.textContent = "Test the lines again";
  }
};

function rowOf({ name, sending, receiving, answers_in, trouble }) {
  const parts = [
    sending && `${sending} to it`,
    receiving && `${receiving} from it`,
    answers_in && `answers in ${answers_in}`,
    trouble,
  ];
  return make("p", { class: "row" },
    make("b", {}, name),
    make("span", { class: "soft" }, parts.filter(Boolean).join(" · ")));
}
