// How good the results of a job are, in the numbers that its script gives. If
// they change from round to round there are charts, and always a table.

import { chart } from "./chart.js";
import { button, make, writeNumber } from "./draw.js";
import { ask } from "./node.js";

/** Whoever wants more rows than this gets them from the terminal. */
const MOST_ROWS = 100;

/** The number of the job whose metrics our owner wants to see, if any. */
let opened;
/** What the node said last, and about which job. */
let answer = {};
/** The column that our owner has sorted the table by, if any. */
let sorting;

/** Asks the node for the metrics that our owner wants to see, if any. */
export async function askForMetrics({ jobs }) {
  const job = jobs.find(({ number }) => number === opened);
  if (!job) return;
  // Once a job has ended, they do not change any more.
  if (!job.is_running && answer.job === job.number && answer.isComplete) return;
  const table = await ask("/metrics", { job: job.number });
  answer = { ...table, job: job.number, isComplete: !job.is_running };
}

/** The button that shows them, or hides them. */
export function showMetrics({ number, has_metrics }) {
  const isOpen = opened === number;
  const openOrClose = () => {
    opened = isOpen ? undefined : number;
    sorting = undefined;
    dispatchEvent(new Event("refresh"));
  };
  // Even if the results are deleted in the meantime, they can be hidden.
  const isUseful = has_metrics || isOpen;
  return isUseful && button(isOpen ? "Hide metrics" : "Metrics", openOrClose, "text");
}

/** The metrics of a job, if our owner wants to see them. */
export function metricsOf({ number }) {
  const { job, names, rows } = answer;
  if (opened !== number || job !== number || !rows.length) return undefined;
  return make("div", { class: "metrics" },
    charts(names, rows),
    table(names, rows),
    rows.length > MOST_ROWS && make("p", { class: "soft" },
      `These are ${MOST_ROWS} of ${rows.length} rows. "mulo metrics ${number}" shows them all.`));
}

function charts(names, rows) {
  const rounds = [...Map.groupBy(rows, ({ round }) => round)];
  const valuesIn = (column) => rounds.map(([round, units]) =>
    ({ round, values: units.map(({ values }) => values[column]) }));
  const drawings = names.map((name, column) => chart(name, valuesIn(column)));
  const haveDots = rounds.some(([, units]) => units.length > 1);
  return drawings.some((drawing) => drawing) && make("div", { class: "charts" },
    ...drawings,
    haveDots && make("p", { class: "soft" }, "Each dot is a unit. The line is their average."));
}

function table(names, rows) {
  const hasRounds = rows[0].round !== null;
  const titles = [...(hasRounds ? ["round"] : []), "unit", ...names];
  const lines = rows.map(({ round, unit, values }) =>
    [...(hasRounds ? [round] : []), unit, ...values]);
  // Usually the latest round matters most.
  const { column, isDescending } = sorting ?? { column: 0, isDescending: hasRounds };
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
