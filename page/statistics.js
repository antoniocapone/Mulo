// What machines say about themselves: what they are, and how busy they are now.
//
// A machine has to measure itself to answer, and this keeps its GPU awake. So
// they are asked only while our owner has them on the screen.

import { find, make } from "./draw.js";
import { ask, askAgainAfter } from "./node.js";

/** What each machine has said, line by line, under its fingerprint. */
let descriptions = {};
const askNowAndThen = askAgainAfter(3000);

/** To be called every second. Nobody waits for the answers, which may take some seconds. */
export async function askForStatistics({ fingerprint, lending }) {
  // Our owner may also be choosing other machines for a job, in a dialog.
  const wantsAll = !find("send").hidden || document.querySelector("dialog[open] .places");
  const askAll = async () => { descriptions = await ask("/machines"); };
  // To choose what to hide, our owner looks at this machine alone.
  const askThisOne = async () => { descriptions = { [fingerprint]: await ask("/machine") }; };
  if (wantsAll) {
    await askNowAndThen("all", askAll);
  } else if (!find("lend").hidden) {
    // Whoever hides something wants to see at once that it is gone.
    await askNowAndThen(`this one without ${lending.hidden}`, askThisOne);
  }
}

/** What a machine says about itself, in some lines that are ready for the screen. */
export function describeMachine({ fingerprint }) {
  const lines = descriptions[fingerprint] ?? [];
  return lines.map((line) => make("span", { class: "description" }, line));
}
