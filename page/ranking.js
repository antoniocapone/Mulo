// All attempts at the same job, from the best to the worst, with the settings that make
// them different. The metrics of one job are in metrics.js.

import { button, make } from "./draw.js";
import { ask } from "./node.js";

/** The number of the job whose attempts our owner wants to compare, if any. */
let opened;
/** What the node said last, and about which job. */
let answer = {};

/** Asks the node for the attempts that our owner wants to see, if any. */
export async function askForRanking() {
  const job = opened;
  if (job === undefined) return;
  try {
    answer = { ...(await ask("/ranking", { job })), job };
  } catch {
    // It has made room for newer jobs.
    opened = undefined;
  }
}

/** The button that shows them, or hides them. */
export function showRanking({ number, manifest }, { jobs }) {
  const isOpen = opened === number;
  const hasOthers = jobs.some((other) => other.number !== number && other.manifest === manifest);
  const openOrClose = () => {
    opened = isOpen ? undefined : number;
    dispatchEvent(new Event("refresh"));
  };
  return (hasOthers || isOpen)
    && button(isOpen ? "Hide attempts" : "Compare attempts", openOrClose, "text");
}

/** The attempts at this job, if our owner wants to see them. */
export function rankingOf({ number }) {
  if (opened !== number || answer.job !== number) return undefined;
  const { settings, measure, rows } = answer;
  const titles = [...settings, ...(measure ? [measure, "best round"] : []), "job", "on", "state"];
  const line = (row) => {
    const result = measure ? [row.result, row.round] : [];
    const cells = [...row.settings, ...result, row.job, row.on, row.state];
    return make("tr", { class: row.job === number ? "this" : "" },
      ...cells.map((cell) => make("td", {}, cell === null ? "" : String(cell))));
  };
  return make("div", { class: "metrics" },
    make("div", { class: "table" },
      make("table", { class: "ranking" },
        make("thead", {}, make("tr", {}, ...titles.map((title) => make("th", {}, title)))),
        make("tbody", {}, ...rows.map(line)))),
    !measure && make("p", { class: "soft" },
      "To see the best first, say in the manifest which number matters, for example "
      + "best = \"lowest loss\" under [work]."));
}
