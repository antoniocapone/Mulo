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
    "No job was sent yet. ",
    make("a", { href: "#send" }, "Send one"));
  show(find("job-list"), ...(jobs.length ? jobs.map(card) : [none]));
}

function card(job) {
  const title = `Job ${job.number} · ${job.state}`;
  const [mainButton, ...otherButtons] = buttons(job);
  return make("article", { class: "card job" },
    make("div", { class: "row" },
      make("div", {},
        make("b", {}, job.name),
        make("p", { class: job.has_failed ? "bad" : "soft" }, title)),
      mainButton),
    grid(job),
    opened === job.number
      ? make("pre", {}, job.lines.join("\n"))
      : make("p", {}, job.last_line),
    make("div", { class: "others" }, ...otherButtons));
}

/** What our owner can do with a job. What matters most comes first. */
function buttons(job) {
  const openResults = (look) => job.results &&
    button("Open results", () => command({ OpenResults: { job: job.number } }), look);
  if (job.is_running) return [button("Cancel", () => cancel(job), "text bad"), showLines(job)];
  if (job.is_done) return [openResults(), showLines(job), job.rounds && addRounds(job)];
  return [button("Resume", () => resume(job)), showLines(job), openResults("text")];
}

function showLines({ number, last_line }) {
  const isOpen = opened === number;
  const openOrClose = () => {
    opened = isOpen ? undefined : number;
    dispatchEvent(new Event("refresh"));
  };
  return last_line && button(isOpen ? "Show less" : "Show more", openOrClose, "text");
}

async function cancel({ number, name }) {
  const agrees = await askOwner({
    title: `Cancel ${name}?`,
    text: "It stops on all machines. The results that are ready stay, and you can resume it later.",
    yes: "Cancel the job",
  });
  if (agrees) await command({ Cancel: { job: number } });
}

const resume = ({ number }) => command({ Resume: { job: number, follow: false } });

function addRounds(job) {
  const onclick = async () => {
    const agrees = await askOwner({
      title: `More rounds for ${job.name}?`,
      text: `First write a larger number of rounds in ${job.manifest} and save it. Then the job `
        + "goes on from its last round.",
      yes: "Resume the job",
    });
    if (agrees) await resume(job);
  };
  return button("More rounds", onclick, "text");
}

/** One cell for each unit. The units of a round are on top of each other. */
function grid({ rounds, units_per_round, units }) {
  const cells = (round, length) => Array.from({ length }, (_, unit) => cell(units[round]?.[unit]));
  // The number of units may have changed when the job was resumed.
  const column = (_, round) =>
    make("div", { class: "round" }, ...cells(round, units[round]?.length ?? units_per_round));
  const columns =
    rounds === null ? cells(0, units_per_round) : Array.from({ length: rounds }, column);
  const hasNames = units_per_round * (rounds ?? 1) <= MOST_NAMES;
  return make("div", { class: hasNames ? "units" : "units small" }, ...columns);
}

function cell(assignment) {
  if (!assignment) return make("span", {});
  const { worker, is_done } = assignment;
  return make("span", { class: is_done ? "done" : "running", title: worker }, worker);
}
