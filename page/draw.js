// Builds what the page shows.
//
// Every second the node says how things are, and all that depends on it is
// built again. This is simpler than working out what to change. Then only the
// differences reach the screen.

const SVG = "http://www.w3.org/2000/svg";
const TIME_TO_READ = 8000;
let timeToHide;

/** An element that is always in the page. */
export function find(id) {
  return document.getElementById(id);
}

/**
 * Makes an element. Text is only ever added as text, never as HTML, because
 * other people choose the names of their machines and jobs. Missing children
 * are left out.
 */
export function make(tag, attributes, ...children) {
  return complete(document.createElement(tag), attributes, children);
}

/** The same, for the parts of a drawing. */
export function draw(tag, attributes, ...children) {
  return complete(document.createElementNS(SVG, tag), attributes, children);
}

function complete(element, { onclick = null, ...attributes }, children) {
  element.onclick = onclick;
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  element.append(...children.filter((child) => child));
  return element;
}

/** A button may also look "filled", if it matters most, or like "text". */
export function button(text, onclick, look = "") {
  return make("button", { type: "button", class: look, onclick }, text);
}

/** One of the pictures in index.html. */
export function picture(name) {
  return draw("svg", { "aria-hidden": "true" }, draw("use", { href: `#picture-${name}` }));
}

/** Writes "1 unit", but "3 units". */
export function count(number, thing) {
  return `${number} ${thing}${number === 1 ? "" : "s"}`;
}

/** Four digits are enough to compare. src/metrics.rs writes them in the same way. */
export function writeNumber(number) {
  const short = Number(number.toPrecision(4));
  const size = Math.abs(short);
  if (size !== 0 && (size < 0.0001 || size >= 1e9)) return short.toExponential().replace("+", "");
  // A large one may count something, so all of it matters.
  return size >= 1000 ? number.toFixed() : String(short);
}

/** Shows these children, and nothing else, inside an element of the page. */
export function show(element, ...children) {
  children.forEach((child, index) => {
    const old = element.childNodes[index];
    if (old) turnInto(old, child);
    else element.append(child);
  });
  while (element.childNodes.length > children.length) element.lastChild.remove();
}

/**
 * Makes an element of the page equal to a new one, with as few changes as
 * possible. If it were replaced instead, a click could be lost halfway.
 */
function turnInto(old, wanted) {
  if (old.nodeName !== wanted.nodeName) {
    old.replaceWith(wanted);
  } else if (old.nodeType === Node.TEXT_NODE) {
    if (old.data !== wanted.data) old.data = wanted.data;
  } else {
    for (const { name } of [...old.attributes]) {
      if (!wanted.hasAttribute(name)) old.removeAttribute(name);
    }
    for (const { name, value } of wanted.attributes) {
      if (old.getAttribute(name) !== value) old.setAttribute(name, value);
    }
    old.onclick = wanted.onclick;
    show(old, ...wanted.childNodes);
  }
}

/** Tells our owner something, for a while. */
export function tell(text) {
  const message = find("message");
  message.textContent = text;
  // Hiding it first brings it in front of a dialog that is open.
  message.hidePopover();
  message.showPopover();
  clearTimeout(timeToHide);
  timeToHide = setTimeout(() => message.hidePopover(), TIME_TO_READ);
}
