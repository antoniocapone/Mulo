// The section where our owner decides how much of this machine to lend.

import { count, find, make, show } from "./draw.js";
import { command } from "./node.js";

const form = find("lending");
const { hours, from, to, cpus, memory, gpu, longest, cache, libraries } = form.elements;

const HOURS_OF_THE_DAY = Array.from({ length: 24 }, (_, hour) => String(hour));
const LONGEST_UNITS = ["15m", "30m", "1h", "2h", "4h", "8h", "24h"];
const DISK_SPACES = ["5GB", "10GB", "20GB", "50GB", "100GB"];

/** What to ask the node when our owner touches each control. */
const changes = {
  hours: () => ({ hours: hours.value === "some" ? `${from.value}-${to.value}` : hours.value }),
  from: () => changes.hours(),
  to: () => changes.hours(),
  cpus: () => ({ cpus: cpus.valueAsNumber }),
  memory: () => ({ memory: `${memory.value}GB` }),
  gpu: () => (gpu.checked ? { gpu: true } : { no_gpu: true }),
  longest: () => ({ longest: longest.value }),
  cache: () => ({ cache: cache.value }),
  // What was there before goes away, unless it is still written.
  libraries: () => ({ forbid: allowed, allow: libraries.value.split(/[\s,]+/).filter(Boolean) }),
};

/** The libraries that our owner saw before writing others. */
let allowed = [];

/** How many changes the node has yet to confirm. */
let changesOnTheirWay = 0;

form.oninput = describe;
form.onchange = async ({ target }) => {
  changesOnTheirWay += 1;
  try {
    await command({ Share: changes[target.name]() });
  } finally {
    changesOnTheirWay -= 1;
  }
};

// Without this, the key Enter would leave the page.
form.onsubmit = (event) => {
  event.preventDefault();
  libraries.blur();
};

export function showLending({ name, fingerprint, lending, guests }) {
  find("own-name").textContent = name;
  find("own-code").textContent = fingerprint;
  find("gpu-text").textContent = lending.gpu ?? lending.no_gpu;
  find("ring").classList.toggle("turning", lending.is_open);
  // A slider must not run away from whoever is moving it.
  if (!changesOnTheirWay && !form.querySelector("input:active")) moveControls(lending);
  describe();

  const nobody = make("p", { class: "soft" }, "Nobody. Your own jobs always come first.");
  show(find("guests"), ...(guests.length ? guests.map(rowOfGuest) : [nobody]));
}

/** Moves the controls to where the node says that they are. */
function moveControls(lending) {
  cpus.max = lending.all_cpus;
  cpus.value = lending.cpus;
  memory.max = Math.floor(lending.all_gigabytes);
  memory.value = lending.gigabytes;
  gpu.hidden = !lending.gpu;
  gpu.checked = lending.lends_gpu;
  offer(longest, LONGEST_UNITS, lending.longest_unit);
  offer(cache, DISK_SPACES, lending.cache);
  // The names must not change while our owner is writing them.
  if (document.activeElement !== libraries) {
    allowed = lending.libraries;
    libraries.value = allowed.join(", ");
  }

  const [start, end] = lending.hours.split("-");
  const isPartOfTheDay = end !== undefined;
  hours.value = isPartOfTheDay ? "some" : lending.hours;
  if (isPartOfTheDay || !from.value) {
    offer(from, HOURS_OF_THE_DAY, isPartOfTheDay ? start : "22", onTheClock);
    offer(to, HOURS_OF_THE_DAY, isPartOfTheDay ? String(end % 24) : "8", onTheClock);
  }
}

/** Lets our owner choose among these values, and the one in use. */
function offer(select, values, current, write = (value) => value) {
  const all = values.includes(current) ? values : [current, ...values];
  show(select, ...all.map((value) => make("option", { value }, write(value))));
  select.value = current;
}

/** Says in words what the controls say, also while they are moving. */
function describe() {
  find("cpus-text").textContent = `${cpus.value} of ${cpus.max}`;
  find("memory-text").textContent = `${memory.value} of ${memory.max} GB`;
  find("range").hidden = hours.value !== "some";
  const [start, end] = [from, to].map((select) => onTheClock(select.value));
  find("lending-text").textContent = {
    never: "Only your own jobs run here",
    some: `The machines that you trust may use it from ${start} to ${end}`,
    always: "The machines that you trust may use it at any time",
  }[hours.value];

  drawSegments(find("all-cpus"), cpus.max);
  drawSegments(find("lent-cpus"), hours.value === "never" ? 0 : cpus.value);
}

/** Draws the first segments of a ring that has one for each CPU. */
function drawSegments(ring, number) {
  ring.setAttribute("pathLength", cpus.max);
  ring.setAttribute("stroke-dasharray", `${"0.8 0.2 ".repeat(number)} 0 ${cpus.max}`);
}

function onTheClock(hour) {
  return `${hour}:00`;
}

function rowOfGuest(guest) {
  const using = count(guest.cpus, "CPU") + (guest.gpu ? " and the GPU" : "");
  return make("p", { class: "row" },
    make("span", {}, make("b", {}, guest.name), ` runs ${guest.unit}`),
    make("span", { class: "soft" }, using));
}
