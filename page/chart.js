// Draws how a number changes from round to round. Each chart has only one, so
// one colour is enough, and the table below the charts has the exact values.

import { draw, make, writeNumber } from "./draw.js";

// A chart is 300 wide and 150 high, and grows with the page. The line stays
// between these, and the texts are around it.
const [LEFT, RIGHT, TOP, BOTTOM] = [64, 290, 32, 122];

/**
 * A line through the average of each round, and a dot for each of its units.
 * Every round has its number and the `values` of its units, which may be missing
 * or be texts. If they never change, there is nothing to draw.
 */
export function chart(name, rounds) {
  const numbers = rounds.flatMap(({ values }) => values.filter(isNumber));
  const [lowest, highest] = [Math.min(...numbers), Math.max(...numbers)];
  const [first, last] = [rounds[0].round, rounds.at(-1).round];
  if (first === last || !(lowest < highest)) return undefined;

  const width = (RIGHT - LEFT) / (last - first);
  const x = (round) => LEFT + width * (round - first);
  const y = (value) => BOTTOM - ((BOTTOM - TOP) * (value - lowest)) / (highest - lowest);
  const points = rounds.map(({ round, values }) => ({ round, average: averageOf(values) }))
    .filter(({ average }) => average !== null);
  return make("figure", {},
    make("figcaption", {}, name),
    draw("svg", { viewBox: "0 0 300 150", role: "img", "aria-label": `${name}, by round` },
      draw("path", { class: "edges", d: `M${LEFT} ${TOP}H${RIGHT}M${LEFT} ${BOTTOM}H${RIGHT}` }),
      draw("text", { x: LEFT - 8, y: TOP + 4 }, writeNumber(highest)),
      draw("text", { x: LEFT - 8, y: BOTTOM + 4 }, writeNumber(lowest)),
      draw("text", { class: "below", x: LEFT, y: 142 }, String(first)),
      draw("text", { class: "below", x: RIGHT, y: 142 }, String(last)),
      draw("path", { class: "dots", d: dots(rounds, x, y) }),
      draw("path", { class: "line", d: line(points, x, y) }),
      ...points.map((point) => mark(point, x, y, width))));
}

/** Lines have round ends, so one without length is a dot. */
function dots(rounds, x, y) {
  // The only unit of a round is where the line goes, so it needs none.
  const several = rounds.filter(({ values }) => values.length > 1);
  return several.flatMap(({ round, values }) =>
    values.filter(isNumber).map((value) => `M${x(round)} ${y(value)}h0`)).join("");
}

function line(points, x, y) {
  return points.map(({ round, average }, index) => {
    // It is broken where a round has no average.
    const goesOn = points[index - 1]?.round === round - 1;
    return `${goesOn ? "L" : "M"}${x(round)} ${y(average)}h0`;
  }).join("");
}

/**
 * What there is to say about a round. The style shows it when the pointer is
 * there. When it is nowhere, it shows the last.
 */
function mark({ round, average }, x, y, width) {
  return draw("g", {},
    draw("rect", { x: x(round) - width / 2, width, height: 150 }),
    draw("path", { d: `M${x(round)} ${TOP}V${BOTTOM}` }),
    draw("circle", { cx: x(round), cy: y(average), r: 4 }),
    draw("text", { x: RIGHT, y: 14 }, `round ${round}: ${writeNumber(average)}`));
}

const isNumber = (value) => typeof value === "number";

/** Missing if a unit has something else instead, such as "nan". */
function averageOf(values) {
  const present = values.filter((value) => value !== null);
  if (!present.length || !present.every(isNumber)) return null;
  return present.reduce((sum, value) => sum + value) / present.length;
}
