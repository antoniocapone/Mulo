// The section where our owner decides how much of this machine to lend.

import { button, count, find, make, show } from "./draw.js";
import { command } from "./node.js";
import { describeMachine } from "./statistics.js";

const form = find("lending");
const { hours, from, to, cpus, memory, gpu, battery, wake, longest, alone, cache, libraries, told } =
  form.elements;

const HOURS_OF_THE_DAY = Array.from({ length: 24 }, (_, hour) => String(hour));
const LONGEST_UNITS = ["15m", "30m", "1h", "2h", "4h", "8h", "24h"];
const TIMES_ALONE = ["never", "1h", "8h", "24h", "72h", "168h"];
const DISK_SPACES = ["5GB", "10GB", "20GB", "50GB", "100GB"];
/** How early our owner can say that the machine will be theirs again. */
const NOTICES = { "10m": "In 10 minutes", "30m": "In 30 minutes", "1h": "In an hour" };

/** What to ask the node when our owner touches each control. */
const changes = {
  hours: () => ({ hours: hours.value === "some" ? `${from.value}-${to.value}` : hours.value }),
  from: () => changes.hours(),
  to: () => changes.hours(),
  cpus: () => ({ cpus: cpus.valueAsNumber }),
  memory: () => ({ memory: `${memory.value}GB` }),
  gpu: () => (gpu.checked ? { gpu: true } : { no_gpu: true }),
  battery: () => (battery.checked ? { on_battery: true } : { only_plugged_in: true }),
  wake: () => (wake.checked ? { wake: true } : { no_wake: true }),
  longest: () => ({ longest: longest.value }),
  alone: () => ({ alone: alone.value }),
  cache: () => ({ cache: cache.value }),
  // What was there before goes away, unless it is still written.
  libraries: () => ({ forbid: allowed, allow: libraries.value.split(/[\s,]+/).filter(Boolean) }),
  told: ({ checked, value }) => (checked ? { tell: [value] } : { hide: [value] }),
};

/** The libraries that our owner saw before writing others. */
let allowed = [];

/** Whether our owner takes the machine back or has unplugged it, as the node said last. */
let stop = {};

/** How many changes the node has yet to confirm. */
let changesOnTheirWay = 0;

form.oninput = describe;
form.onchange = async ({ target }) => {
  changesOnTheirWay += 1;
  try {
    await command({ Share: changes[target.name](target) });
  } finally {
    changesOnTheirWay -= 1;
  }
};

// Without this, the key Enter would leave the page.
form.onsubmit = (event) => {
  event.preventDefault();
  libraries.blur();
};

export function showLending({ lending, guests, fingerprint }) {
  find("gpu-text").textContent = lending.gpu ?? lending.no_gpu;
  find("ring").classList.toggle("turning", lending.is_open);
  // A slider must not run away from whoever is moving it.
  if (!changesOnTheirWay && !form.querySelector("input:active")) moveControls(lending);
  stop = lending;
  describe();
  show(find("taking-back"), ...waysToTakeItBack(lending));
  show(find("seen-by-others"), ...describeMachine({ fingerprint }));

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
  battery.closest("label").hidden = !lending.has_battery;
  battery.checked = lending.lends_on_battery;
  // Nobody could wake it without a cable.
  wake.closest("label").hidden = !lending.has_cable && !lending.wakes;
  wake.checked = lending.wakes;
  for (const detail of told) {
    detail.checked = !lending.hidden.includes(detail.value);
    const isAboutGpu = ["gpu", "temperature"].includes(detail.value);
    detail.closest("label").hidden = isAboutGpu && !lending.gpu;
  }
  offer(longest, LONGEST_UNITS, lending.longest_unit);
  offer(alone, TIMES_ALONE, lending.alone, (time) => (time === "never" ? "Never go on" : `Go on for ${time}`));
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

/** Our owner can take the machine back, or lend it again in the same hours. */
function waysToTakeItBack({ hours, is_open, stops_at, is_taken_back }) {
  const lendAgain = (text) => button(text, () => command({ Share: { hours } }));
  if (is_taken_back) return [lendAgain("Lend it again")];
  if (stops_at) return [lendAgain("Keep lending it")];
  if (!is_open) return [];
  const notice = ([time, text]) => button(text, () => command({ Share: { stop_in: time } }));
  return [make("span", {}, "Take it back"), ...Object.entries(NOTICES).map(notice)];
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
  find("battery-text").textContent =
    battery.checked ? "Lent even while unplugged" : "Lent only while plugged in";
  find("wake-text").textContent =
    wake.checked ? "Others may wake it for a job" : "Nobody else may wake it";
  find("range").hidden = hours.value !== "some";
  find("lending-text").textContent = describeHours();

  drawSegments(find("all-cpus"), cpus.max);
  const isLent = hours.value !== "never" && !stop.is_taken_back && !stop.is_unplugged;
  drawSegments(find("lent-cpus"), isLent ? cpus.value : 0);
}

function describeHours() {
  if (hours.value === "never") return "Only your own jobs run here";
  if (stop.is_taken_back) return "You have taken it back: only your own jobs run here";
  if (stop.is_unplugged) return "Only your own jobs run here until you plug it in again";
  const [start, end] = [from, to].map((select) => onTheClock(select.value));
  const when = hours.value === "some" ? `from ${start} to ${end}` : "at any time";
  const until = stop.stops_at ? `, but only until ${stop.stops_at}` : "";
  const onBattery = stop.stops_on_battery_at
    ? `. Plug it in again, or they have to stop at ${stop.stops_on_battery_at}` : "";
  return `The machines that you trust may use it ${when}${until}${onBattery}`;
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
