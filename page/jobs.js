// The section with the jobs that our owner has sent.

import { button, find, make, show } from "./draw.js";
import { command } from "./node.js";
import { askOwner } from "./question.js";

/** With more units than this, each one is only a small square. */
const MOST_NAMES = 40;

/** The number of the job whose lines our owner wants to read, if any. */
let opened;

/** What to ask the node, besides the usual. */
export function wantedLines() {
  return opened ? { lines_of: opened } : {};
}

export function showJobs({ jobs }) {
  const none = make("p", { class: "card soft" },
    "No job was sent since the node has started. ",
    make("a", { href: "#send" }, "Send one"));
  show(find("job-list"), ...(jobs.length ? jobs.map(card) : [none]));
}

function card(job) {
  const title = `Job ${job.number} · ${job.state}`;
  const isOpen = opened === job.number;
  const openOrClose = () => {
    opened = isOpen ? undefined : job.number;
    dispatchEvent(new Event("refresh"));
  };
  return make("article", { class: "card job" },
    make("div", { class: "row" },
      make("div", {},
        make("b", {}, job.name),
        make("p", { class: job.has_failed ? "bad" : "soft" }, title)),
      mainButton(job)),
    grid(job),
    isOpen ? make("pre", {}, job.lines.join("\n")) : make("p", {}, job.last_line),
    job.last_line && button(isOpen ? "Show less" : "Show more", openOrClose, "text"));
}

function mainButton(job) {
  if (job.is_running) return button("Cancel", () => cancel(job), "text bad");
  const openResults = () => command({ OpenResults: { job: job.number } });
  return job.results && button("Open results", openResults);
}

async function cancel({ number, name }) {
  const agrees = await askOwner({
    title: `Cancel ${name}?`,
    text: "It stops on all machines. The results that are ready stay.",
    yes: "Cancel the job",
  });
  if (agrees) await command({ Cancel: { job: number } });
}

/** One cell for each unit. The units of a round are on top of each other. */
function grid({ rounds, units_per_round, units }) {
  const cells = (round) =>
    Array.from({ length: units_per_round }, (_, unit) => cell(units[round]?.[unit]));
  const column = (_, round) => make("div", { class: "round" }, ...cells(round));
  const columns = rounds === null ? cells(0) : Array.from({ length: rounds }, column);
  const hasNames = units_per_round * (rounds ?? 1) <= MOST_NAMES;
  return make("div", { class: hasNames ? "units" : "units small" }, ...columns);
}

function cell(assignment) {
  if (!assignment) return make("span", {});
  const { worker, is_done } = assignment;
  return make("span", { class: is_done ? "done" : "running", title: worker }, worker);
}
