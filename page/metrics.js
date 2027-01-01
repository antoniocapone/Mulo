// How good the results of a job are, in the numbers that its script gives. If
// they change from round to round there are charts, and always a table. Our owner
// can compare the job with a few others.

import { chart } from "./chart.js";
import { button, make, writeNumber } from "./draw.js";
import { ask } from "./node.js";

/** Whoever wants more rows than this gets them from the terminal. */
const MOST_ROWS = 100;
/** With more jobs than this to choose from, the older ones are left out. */
const MOST_OTHERS = 10;
/** How the line of each job looks in the charts: these are classes in style.css. */
const LOOKS = ["first", "second", "third", "fourth", "fifth"];

/** The number of the job whose metrics our owner wants to see, if any. */
let opened;
/**
 * The numbers of the jobs to compare it with. Each has the look of its place, and keeps it
 * when our owner leaves out one that came before. So some places may be empty.
 */
let others = [];
/** What the node said last, and about which jobs. */
let answer = {};
/** The column that our owner has sorted the table by, if any. */
let sorting;

/** Asks the node for the metrics that our owner wants to see, if any. */
export async function askForMetrics({ jobs }) {
  const find = (wanted) => jobs.find(({ number }) => number === wanted);
  const job = find(opened);
  if (!job) return;
  const found = others.map(find).filter(Boolean);
  const about = { job: job.number, others: found.map(({ number }) => number).join() };
  const isTheSame = answer.job === about.job && answer.others === about.others;
  // Once the jobs have ended, they do not change any more.
  const isComplete = [job, ...found].every(({ is_running }) => !is_running);
  if (isTheSame && isComplete && answer.isComplete) return;
  // Scripts do not change while a job runs, so it is enough to ask once.
  const comparisons = isTheSame ? answer.comparisons : await ask("/comparison", about);
  answer = { ...(await ask("/metrics", about)), ...about, comparisons, isComplete };
}

/** The button that shows them, or hides them. */
export function showMetrics({ number, has_metrics }) {
  const isOpen = opened === number;
  const openOrClose = () => choose(isOpen ? undefined : number);
  // Even if the results are deleted in the meantime, they can be hidden.
  const isUseful = has_metrics || isOpen;
  return isUseful && button(isOpen ? "Hide metrics" : "Metrics", openOrClose, "text");
}

/** Shows the metrics of this job from now on, if any, and those of others next to them. */
function choose(job, next = []) {
  [opened, others, sorting] = [job, next, undefined];
  dispatchEvent(new Event("refresh"));
}

/** Shows those of one more job, in the first empty place, or leaves it out again. */
function addOrLeaveOut(number) {
  const wanted = others.includes(number) ? number : undefined;
  const place = others.indexOf(wanted);
  const next = [...others];
  next[place < 0 ? next.length : place] = wanted === undefined ? number : undefined;
  choose(opened, next);
}

/** What makes a job different from the others, as far as few words can say it. */
function nameOf({ number, name, settings }, job) {
  const difference = name === job.name ? settings : name;
  return difference ? `Job ${number} (${difference})` : `Job ${number}`;
}

/** The metrics of a job, if our owner wants to see them. */
export function metricsOf(job, jobs) {
  const { names, rows, comparisons } = answer;
  if (opened !== job.number || answer.job !== opened || !rows.length) return undefined;
  return make("div", { class: "metrics" },
    jobsToCompare(job, jobs),
    charts(names, rows, (number) => {
      const other = jobs.find((other) => other.number === number);
      return other ? nameOf(other, job) : `Job ${number}`;
    }),
    ...comparisons.map(describeChanges),
    table(names, rows),
    rows.length > MOST_ROWS && make("p", { class: "soft" },
      `These are ${MOST_ROWS} of ${rows.length} rows. "mulo metrics ${opened}" shows them all.`));
}

/** A button for each job that this one can be compared with. */
function jobsToCompare(job, jobs) {
  const possible = jobs.filter(({ number, has_metrics }) =>
    others.includes(number) || (has_metrics && number !== job.number));
  const isFull = others.filter(Boolean).length === LOOKS.length - 1;
  const option = (other) => {
    const isChosen = others.includes(other.number);
    const onclick = () => addOrLeaveOut(other.number);
    const unavailable = isFull && !isChosen ? { disabled: "" } : {};
    const attributes = { type: "button", "aria-pressed": isChosen, onclick, ...unavailable };
    return make("button", attributes, nameOf(other, job));
  };
  // Whoever changes something and sends the job again wants to know what it has changed.
  const [attempts, rest] = [true, false].map((wanted) =>
    possible.filter(({ manifest }) => (manifest === job.manifest) === wanted));
  // Whatever happens in the meantime, the choice can be undone.
  const isOffered = ({ number }, index) => index < MOST_OTHERS || others.includes(number);
  return possible.length > 0 && make("div", { class: "options", role: "group" },
    make("span", {}, "Compare with"),
    ...[...attempts, ...rest].filter(isOffered).map(option));
}

/** What the later of two jobs has done otherwise. */
function describeChanges({ title, changes }) {
  return make("div", {},
    make("p", {}, title),
    make("ul", {}, ...changes.map((change) => make("li", {}, change))));
}

function charts(names, rows, nameOfJob) {
  // Independent units have no round, so there is nothing to draw.
  const units = rows.filter(({ round }) => round !== null);
  const jobs = [...Map.groupBy(units, ({ job }) => job)].map(([job, units]) => ({
    text: nameOfJob(job),
    look: LOOKS[job === opened ? 0 : others.indexOf(job) + 1],
    rounds: [...Map.groupBy(units, ({ round }) => round)],
  }));
  const valuesIn = (column) => jobs.map(({ look, rounds }) => ({
    look,
    rounds: rounds.map(([round, units]) => ({
      round, values: units.map(({ values }) => values[column]),
    })),
  }));
  const drawings = names.map((name, column) => chart(name, valuesIn(column)));
  if (!drawings.some((drawing) => drawing)) return undefined;

  const isAlone = jobs.length === 1;
  const haveManyUnits = jobs.some(({ rounds }) => rounds.some(([, units]) => units.length > 1));
  const explanation = isAlone
    ? "Each dot is a unit. The line is their average."
    : "Each line is the average of the units.";
  return make("div", { class: "charts" },
    (!isAlone || jobs[0].look !== LOOKS[0]) && make("p", { class: "legend" },
      ...jobs.map(({ text, look }) => make("span", { class: look }, text))),
    ...drawings,
    haveManyUnits && make("p", { class: "soft" }, explanation));
}

function table(names, rows) {
  const hasJobs = rows.some(({ job }) => job !== rows[0].job);
  const hasRounds = rows.some(({ round }) => round !== null);
  const numbers = [hasJobs && "job", hasRounds && "round", "unit"].filter((title) => title);
  const titles = [...numbers, ...names];
  const lines = rows.map((row) => [...numbers.map((title) => row[title]), ...row.values]);
  // Usually the latest round matters most.
  const { column, isDescending } = sorting
    ?? { column: hasRounds ? numbers.indexOf("round") : 0, isDescending: hasRounds };
  lines.sort((one, other) => compare(one[column], other[column], isDescending));

  const title = (text, index) => {
    const isChosen = index === column;
    const sort = () => {
      sorting = { column: index, isDescending: isChosen && !isDescending };
      dispatchEvent(new Event("refresh"));
    };
    const order = isDescending ? "descending" : "ascending";
    return make("th", { "aria-sort": isChosen ? order : "none" }, button(text, sort));
  };
  const cell = (value) => make("td", {}, typeof value === "number" ? writeNumber(value) : value);
  const line = (values) => make("tr", {}, ...values.map(cell));
  return make("div", { class: "table" },
    make("table", {},
      make("thead", {}, make("tr", {}, ...titles.map(title))),
      make("tbody", {}, ...lines.slice(0, MOST_ROWS).map(line))));
}

/** Texts, such as "nan", come after all numbers, and what is missing at the end. */
function compare(one, other, isDescending) {
  const kind = (value) => (value === null ? 2 : Number(typeof value === "string"));
  if (kind(one) !== kind(other)) return kind(one) - kind(other);
  const order = one < other ? -1 : Number(one > other);
  return isDescending ? -order : order;
}
