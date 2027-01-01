// The section with the jobs that our owner has sent.

import { noteOf, writeNote } from "./archive.js";
import { button, find, make, show, tell } from "./draw.js";
import { metricsOf, showMetrics } from "./metrics.js";
import { rankingOf, showRanking } from "./ranking.js";
import { command } from "./node.js";
import { askForMachines, askOwner } from "./question.js";
import { watchJob } from "./terminal.js";

/** With more units than this, each one is only a small square. */
const MOST_NAMES = 40;

/** The number of the job whose lines our owner wants to read, if any. */
let opened;

/** What to ask the node, besides the usual. */
export function wantedLines() {
  return { lines_of: opened };
}

export function showJobs(status) {
  const hasJobs = status.jobs.length > 0;
  const cards = status.jobs.filter((job) => job.is_found).map((job) => card(job, status));
  const none = make("p", { class: "card soft" }, ...(hasJobs
    ? ["No job has all these words in its name, settings, note or state."]
    : ["No job was sent yet. ", make("a", { href: "#send" }, "Send one")]));
  find("archive").hidden = !hasJobs;
  show(find("job-list"), ...(cards.length ? cards : [none]));
  find("leaving").textContent = status.leaving ?? "";
  find("leaving").hidden = !status.leaving;
  find("notify").hidden = !status.notify;
  find("notify-command").textContent = status.notify ?? "";
}

function card(job, status) {
  const [mainButton, ...otherButtons] = buttons(job, status);
  return make("article", { class: "card job" },
    make("div", { class: "row" },
      make("div", {},
        make("b", {}, job.name),
        make("p", { class: job.has_failed ? "bad" : "soft" }, describe(job))),
      mainButton),
    ...noteOf(job),
    grid(job),
    job.best && make("p", {}, `Best: ${job.best}`),
    ...(opened === job.number ? lastLines(job) : [make("p", {}, job.last_line)]),
    rankingOf(job),
    metricsOf(job, status.jobs),
    make("div", { class: "others" }, ...otherButtons));
}

/** Which job it is and how it is going, such as `Job 3 · 2 of 9 rounds done, now on pc`. */
function describe({ number, settings, only_on, state, runs_on, time_left }) {
  const chosen = only_on.map(({ name }) => name);
  const now = [
    state,
    runs_on.length && `now on ${runs_on.join(" and ")}`,
    time_left && `${time_left} left`,
  ];
  const parts = [
    `Job ${number}`,
    settings,
    chosen.length && `only on ${chosen.join(" and ")}`,
    now.filter(Boolean).join(", "),
  ];
  return parts.filter(Boolean).join(" · ");
}

/** What a job has said, or only the end of it if it has said a lot. */
function lastLines({ lines, log }) {
  return [
    make("pre", {}, lines.join("\n")),
    log && make("p", {}, `All that it has said is in ${log}`),
  ];
}

/** What our owner can do with a job. What matters most comes first. */
function buttons(job, status) {
  const openResults = (look) => job.results &&
    button("Open results", () => command({ OpenResults: { job: job.number } }), look);
  const details = [watchJob(job), showLines(job), showMetrics(job), showRanking(job, status),
    writeNote(job)];
  if (job.is_running) {
    return [
      button("Cancel", () => cancel(job), "text bad"),
      ...details,
      button("Move", () => move(job, status), "text"),
      job.could_come_first && button("Put first", () => putFirst(job), "text"),
    ];
  }
  if (job.is_cleaned) return [undefined, ...details, openResults("text")];
  if (job.is_done) return [openResults(), ...details, job.rounds && addRounds(job, status)];
  return [
    button("Resume", () => resume(job)),
    ...details,
    openResults("text"),
    button("Resume elsewhere", () => resumeElsewhere(job, status), "text"),
  ];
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

async function move(job, status) {
  // Nothing of it is kept before its end.
  const hasOneUnit = job.units_per_round === 1 && (job.rounds ?? 1) === 1;
  const machines = await askForMachines(status, job, {
    title: `Where should ${job.name} go on?`,
    text: hasOneUnit
      ? "It is a single unit, so on another machine it begins again from nothing."
      : "What is done stays as it is. What is running on a machine that you leave out begins "
        + "again on another one.",
    yes: "Move the job",
  });
  if (!machines) return;
  await command({ Move: { job: job.number, on: machines, start_again: hasOneUnit } });
}

async function putFirst({ number }) {
  const answer = await command({ PutFirst: { job: number } });
  tell(answer.join(" "));
}

/** Without `machines`, it goes on where it was before. */
const resume = ({ number }, machines) =>
  command({ Resume: { job: number, on: machines, follow: false } });

async function resumeAfterAsking(job, status, title, text) {
  const machines = await askForMachines(status, job, { title, text, yes: "Resume the job" });
  if (machines) await resume(job, machines);
}

const resumeElsewhere = (job, status) =>
  resumeAfterAsking(job, status, `Where should ${job.name} go on?`,
    "What is done stays as it is. The machines that you choose here do the rest.");

function addRounds(job, status) {
  const first = job.ended_early
    ? "It ended early, because it was not getting better any more. If you want it to try for longer, "
      + "it"
    : `First write a larger number of rounds in ${job.manifest} and save it. Then the job`;
  const onclick = () => resumeAfterAsking(job, status, `More rounds for ${job.name}?`,
    `${first} goes on from its last round, on the machines that you choose here.`);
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
