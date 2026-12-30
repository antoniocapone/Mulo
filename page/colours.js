// Shows a line of a program in the colours that the program has chosen.
//
// They are codes in the middle of the text, such as "\x1b[32m", which means green from here
// on. src/text.rs takes away all other codes before a line gets here.

import { make } from "./draw.js";

const CODE = /\x1b\[([\d;:]*)m/;
/** What the numbers in a code change, besides the colours. */
const CHANGES = {
  1: { fontWeight: "bold" },
  2: { opacity: "0.65" },
  3: { fontStyle: "italic" },
  4: { textDecoration: "underline" },
  22: { fontWeight: "", opacity: "" },
  23: { fontStyle: "" },
  24: { textDecoration: "" },
};
/** Besides the 16 colours that have a name, there is a cube with six shades on each side. */
const SHADES = [0, 95, 135, 175, 215, 255];

/** The parts of a line, each one with its look. */
export function coloured(line) {
  const parts = [];
  let look = {};
  for (const [index, piece] of line.split(CODE).entries()) {
    // The odd ones are the codes.
    if (index % 2 === 1) look = change(look, piece);
    else if (piece) parts.push(withLook(piece, look));
  }
  return parts;
}

function withLook(text, look) {
  if (Object.keys(look).length === 0) return text;
  const part = make("span", {}, text);
  // The browser refuses styles in the page, but not those that our own files choose.
  Object.assign(part.style, look);
  return part;
}

/** How the text looks after a code. */
function change(look, code) {
  // Without a number, it means 0.
  const numbers = code.split(";").map(Number);
  while (numbers.length > 0) {
    const number = numbers.shift();
    const [tens, units] = [Math.floor(number / 10), number % 10];
    if (number === 0) look = {};
    else if (number in CHANGES) look = { ...look, ...CHANGES[number] };
    else if (tens === 3) look = { ...look, color: colour(units, numbers) };
    else if (tens === 4) look = { ...look, backgroundColor: colour(units, numbers) };
    // These are the bright ones.
    else if (tens === 9) look = { ...look, color: fromTheTable(8 + units) };
    else if (tens === 10) look = { ...look, backgroundColor: fromTheTable(8 + units) };
  }
  return look;
}

/** The colour with this number. After an 8, the numbers that follow say which one it is. */
function colour(number, others) {
  if (number === 9) return ""; // The usual one.
  if (number < 8) return fromTheTable(number);
  if (others.shift() === 5) return fromTheTable(others.shift());
  return `rgb(${others.splice(0, 3).join(" ")})`;
}

/** One of the 256 colours that every terminal knows. */
function fromTheTable(number) {
  if (number < 16) return `var(--colour-${number})`;
  if (number >= 232) {
    const grey = 8 + 10 * (number - 232);
    return `rgb(${grey} ${grey} ${grey})`;
  }
  const place = number - 16;
  const sides = [Math.floor(place / 36), Math.floor(place / 6) % 6, place % 6];
  return `rgb(${sides.map((side) => SHADES[side]).join(" ")})`;
}
