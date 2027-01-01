// Draws how a number changes from round to round, in one job or in a few.
// Each chart has only one number, and the table below the charts has the exact values.

import { draw, make, writeNumber } from "./draw.js";

// A chart is 300 wide and 150 high, and grows with the page. The lines stay
// between these, and the texts are around them.
const [LEFT, RIGHT, TOP, BOTTOM] = [64, 290, 32, 122];
/** With several lines, what there is to say about a round takes one more row. */
const HEIGHT_OF_A_ROW = 14;
/** That row has room for five values this far from each other. */
const WIDTH_OF_A_VALUE = 60;

/**
 * Draws a line through the average of each round. Every line has a `look`, which
 * is its class in style.css, and `rounds`. Each of these has its number and the
 * `values` of its units, which may be missing or be texts. If they never change,
 * there is nothing to draw.
 */
export function chart(name, lines) {
  const rounds = lines.flatMap((line) => line.rounds);
  const curves = lines.map(({ look, rounds }) => ({ look, points: averagesOf(rounds) }));
  // The dots of several lines would be hard to tell apart. The only unit of a round
  // is where the line goes, so it needs none.
  const isAlone = lines.length === 1;
  const withDots = isAlone ? rounds.filter(({ values }) => values.length > 1) : [];

  const numbers = curves.flatMap(({ points }) => [...points.values()])
    .concat(withDots.flatMap(({ values }) => values.filter(isNumber)));
  const [lowest, highest] = [Math.min(...numbers), Math.max(...numbers)];
  const numbersOfRounds = rounds.map(({ round }) => round);
  const [first, last] = [Math.min(...numbersOfRounds), Math.max(...numbersOfRounds)];
  if (first === last || !(lowest < highest)) return undefined;

  const top = isAlone ? TOP : TOP + HEIGHT_OF_A_ROW;
  const width = (RIGHT - LEFT) / (last - first);
  const x = (round) => LEFT + width * (round - first);
  const y = (value) => BOTTOM - ((BOTTOM - top) * (value - lowest)) / (highest - lowest);
  const roundsToMark = [...new Set(curves.flatMap(({ points }) => [...points.keys()]))]
    .sort((one, other) => one - other);
  return make("figure", {},
    make("figcaption", {}, name),
    draw("svg", { viewBox: "0 0 300 150", role: "img", "aria-label": `${name}, by round` },
      draw("path", { class: "edges", d: `M${LEFT} ${top}H${RIGHT}M${LEFT} ${BOTTOM}H${RIGHT}` }),
      draw("text", { x: LEFT - 8, y: top + 4 }, writeNumber(highest)),
      draw("text", { x: LEFT - 8, y: BOTTOM + 4 }, writeNumber(lowest)),
      draw("text", { class: "below", x: LEFT, y: 142 }, String(first)),
      draw("text", { class: "below", x: RIGHT, y: 142 }, String(last)),
      draw("path", { class: `dots ${lines[0].look}`, d: dots(withDots, x, y) }),
      // The first line matters most, so it goes over the others.
      ...curves.map(({ look, points }) =>
        draw("path", { class: `line ${look}`, d: line(points, x, y) })).reverse(),
      ...roundsToMark.map((round) => mark(round, curves, { x, y, top, width }))));
}

/** Lines have round ends, so one without length is a dot. */
function dots(rounds, x, y) {
  return rounds.flatMap(({ round, values }) =>
    values.filter(isNumber).map((value) => `M${x(round)} ${y(value)}h0`)).join("");
}

function line(points, x, y) {
  return [...points].map(([round, average]) =>
    // It is broken where a round has no average.
    `${points.has(round - 1) ? "L" : "M"}${x(round)} ${y(average)}h0`).join("");
}

/**
 * What there is to say about a round. The style shows it when the pointer is
 * there. When it is nowhere, it shows the last.
 */
function mark(round, curves, { x, y, top, width }) {
  const values = curves.map(({ look, points }) => ({ look, value: points.get(round) }));
  const here = values.filter(({ value }) => value !== undefined);
  return draw("g", {},
    draw("rect", { x: x(round) - width / 2, width, height: 150 }),
    draw("path", { d: `M${x(round)} ${top}V${BOTTOM}` }),
    ...here.map(({ look, value }) => point(look, x(round), y(value))),
    ...describe(round, values));
}

/** With several lines, each value has the colour of its own next to it. */
function describe(round, values) {
  const text = (words, x, row) => draw("text", { x, y: 14 + row * HEIGHT_OF_A_ROW }, words);
  if (values.length === 1) {
    return [text(`round ${round}: ${writeNumber(values[0].value)}`, RIGHT, 0)];
  }
  const end = (index) => RIGHT - WIDTH_OF_A_VALUE * (values.length - 1 - index);
  return [
    text(`round ${round}`, RIGHT, 0),
    ...values.flatMap(({ look, value }, index) => [
      text(value === undefined ? "–" : writeNumber(value), end(index) - 12, 1),
      point(look, end(index) - 4, 10 + HEIGHT_OF_A_ROW),
    ]),
  ];
}

const point = (look, cx, cy) => draw("circle", { class: look, cx, cy, r: 4 });

const isNumber = (value) => typeof value === "number";

/** The average of each round, by its number. Some may have none. */
function averagesOf(rounds) {
  const averages = rounds.map(({ round, values }) => [round, averageOf(values)]);
  return new Map(averages.filter(([, average]) => average !== undefined));
}

/** Missing if a unit has something else instead, such as "nan". */
function averageOf(values) {
  const present = values.filter((value) => value !== null);
  if (!present.length || !present.every(isNumber)) return undefined;
  return present.reduce((sum, value) => sum + value) / present.length;
}
