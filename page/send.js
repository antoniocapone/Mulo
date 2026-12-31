// The section where our owner chooses a job, says how and where it runs, and sends it.

import { pickManifest } from "./chooser.js";
import { button, count, find, make, picture, show } from "./draw.js";
import { recall, remember } from "./memory.js";
import { ask, command } from "./node.js";
import { askForText } from "./question.js";
import { leaveOutStrangers, showPlaces } from "./where.js";

const MOST_FAMILIAR = 5;
const form = find("chosen");

/** The job that our owner is looking at, as the node describes it. */
let chosen;
/** The fingerprints of the only machines that it may go to. If there are none, it may go to all. */
let machines = [];
/** The manifests that were chosen before, each with what our owner wanted when they sent it. */
let familiar = recall("manifests", []);

find("open").onclick = async () => {
  const path = await pickManifest();
  if (path) await choose(path);
};

find("new").onclick = async () => {
  // Without a place, the node shows the home of our owner.
  const { path } = await ask("/folder");
  const folder = await askForText(`${path}/my-training`, {
    title: "Where should the new job be?",
    text: "This makes a folder with a small training that works as it is. Then you put your own "
      + "network and data in it.",
    yes: "Make it",
  });
  if (folder === undefined) return;
  const [manifest] = await command({ NewJob: { folder: folder.trim() } });
  await choose(manifest);
};

for (const id of ["division", "first", "settings"]) {
  find(id).oninput = () => dispatchEvent(new Event("refresh"));
}

form.onsubmit = async (event) => {
  event.preventDefault();
  const { path, name } = chosen;
  const [units, first] = [otherUnits(), comesFirst()];
  // Each attempt gets a folder of its own.
  const results = attempts() > 1 ? undefined : form.elements.results.value.trim();
  const { set, tried } = otherSettings();
  await command({
    Submit: { manifests: [path], results, on: machines, units, set, tried, first },
  });
  rememberFirst({ path, name, units, machines });
  chosen = undefined;
  location.hash = "jobs";
};

export function showSending(status) {
  show(find("familiar"), ...familiar.map(tile));
  form.hidden = !chosen;
  if (!chosen) return;

  find("chosen-name").textContent = chosen.name;
  showPlan(chosen);
  showDivision(chosen.work);
  showAttempts();
  // The units of a job that is split run next to those of the others, so nobody is first.
  const isInLine = ({ is_running, units_per_round }) => is_running && units_per_round === 1;
  find("first").hidden = wantedUnits() > 1 || !status.jobs.some(isInLine);
  machines = leaveOutStrangers(status, machines);
  showPlaces(find("places"), status, {
    job: { path: chosen.path, units: otherUnits(), first: comesFirst() },
    isWhole: wantedUnits() === 1,
    chosen: machines,
    choose: pickMachines,
  });
}

function showPlan({ work, limits, libraries, waits_for, folder }) {
  const rows = [
    ["Split into", work.kind === "map" && count(work.units, "unit")],
    ["Rounds", work.rounds],
    ["Each unit gets a part of", wantedUnits() > 1 && work.divide.join(" and ")],
    ["Also keeps", work.best && `the round with the ${work.best}`],
    ["Ends early", work.patience && `after ${count(work.patience, "round")} without a better one`],
    ["Each unit needs", describeLimits(limits)],
    ["Brings", libraries.join(", ")],
    ["Waits for", waits_for.map((job) => `job ${job}`).join(" and ")],
    ["Its files", button(folder, openFiles, "text")],
  ];
  const rowsToShow = rows.filter(([, content]) => content);
  show(find("chosen-plan"), ...rowsToShow.flatMap(([title, content]) =>
    [make("dt", {}, title), make("dd", {}, content)]));
}

/** Lets our owner choose between a whole training and one that is split. */
function showDivision({ kind, divide }) {
  // The number of independent units means something to their script.
  const isTraining = kind === "rounds";
  const isSplit = isTraining && wantedUnits() > 1;
  find("division").hidden = !isTraining;
  find("units").hidden = !isSplit;
  // Without this, a wrong number that nobody can see would keep the job from being sent.
  form.elements.units.disabled = !isSplit;
  const whole = "One machine at a time does all of it.";
  const split = "In each round every unit trains a copy, and the average of all copies goes on.";
  const advice = "This is of use only if the script gives different data to each unit.";
  find("division-text").textContent = !isSplit ? whole
    : divide.length ? split : `${split} ${advice}`;
}

/** How many units each round is going to have. */
function wantedUnits() {
  const { division, units } = form.elements;
  if (chosen.work.kind === "map") return chosen.work.units;
  if (division.value === "whole") return 1;
  // While our owner is writing, there may be no number.
  return units.validity.valid ? units.valueAsNumber : 2;
}

/** The same, but only if this is not what the manifest says. */
function otherUnits() {
  const units = wantedUnits();
  return units === chosen.work.units ? undefined : units;
}

/** What is written for each setting of the manifest. */
function writtenSettings() {
  return Object.entries(chosen.settings).map(([name, value], index) => {
    const text = find("setting-list").querySelectorAll("input")[index].value.trim();
    // The manifest may have a text with a comma, which is a single value.
    const isOther = text !== String(value);
    return { name, text, isOther, count: isOther ? text.split(",").length : 1 };
  });
}

/** Those that are not what the manifest says: with one value, or with several to try. */
function otherSettings() {
  const others = writtenSettings().filter(({ isOther }) => isOther);
  const write = ({ name, text }) => `${name}=${text}`;
  return {
    set: others.filter(({ count }) => count === 1).map(write),
    tried: others.filter(({ count }) => count > 1).map(write),
  };
}

/** How many jobs there will be, one for each combination of the values. */
function attempts() {
  return writtenSettings().reduce((all, setting) => all * setting.count, 1);
}

function showAttempts() {
  const number = attempts();
  find("settings").hidden = !Object.keys(chosen.settings).length;
  find("attempts").textContent = number > 1 ? `Now this sends ${number} jobs.` : "";
  // Nobody can choose a folder for all of them.
  form.elements.results.closest("label").hidden = number > 1;
}

/** Whether our owner wants it to come before their other jobs. */
function comesFirst() {
  return !find("first").hidden && form.elements.first.checked;
}

const openFiles = () => command({ OpenFiles: { manifest: chosen.path } });

function pickMachines(picked) {
  machines = picked;
  dispatchEvent(new Event("refresh"));
}

function tile({ path, name }) {
  const isChosen = path === chosen?.path;
  const onclick = () => choose(path);
  return make("button", { type: "button", title: path, "aria-pressed": isChosen, onclick },
    picture("manifest"), name);
}

function describeLimits({ cpus, memory, gpu, gpu_memory, timeout }) {
  const needs = [count(cpus, "CPU"), memory];
  const aGpu = gpu_memory ? `a GPU with ${gpu_memory} free` : "a GPU";
  if (gpu === "required") needs.push(aGpu);
  if (gpu === "preferred") needs.push(`${aGpu} if there is one`);
  return `${needs.join(", ")}, for ${timeout} at most`;
}

async function choose(path) {
  const before = familiar.find((manifest) => manifest.path === path);
  try {
    chosen = { path, ...(await ask("/manifest", { path })) };
    fillIn(chosen, before);
    rememberFirst({ ...before, path, name: chosen.name });
  } catch (error) {
    // If there is something wrong with it, it is not worth remembering.
    forget(path);
    throw error;
  } finally {
    dispatchEvent(new Event("refresh"));
  }
}

/** Begins from what our owner wanted the last time, or from what the manifest says. */
function fillIn({ work, results, settings }, before) {
  // These stay as they are while our owner writes in them.
  find("setting-list").replaceChildren(...Object.entries(settings).map(([name, value]) =>
    make("label", { class: "field" }, name,
      make("input", { value, required: "", spellcheck: "false", autocomplete: "off" }))));
  const units = before?.units ?? work.units;
  machines = before?.machines ?? [];
  form.elements.division.value = units === 1 ? "whole" : "split";
  // Whoever splits a whole training after all needs a number to begin from.
  form.elements.units.value = units === 1 ? Math.max(work.units, 2) : units;
  form.elements.results.value = results;
  form.elements.first.checked = false;
}

function rememberFirst(manifest) {
  forget(manifest.path);
  familiar = [manifest, ...familiar].slice(0, MOST_FAMILIAR);
  remember("manifests", familiar);
}

function forget(path) {
  familiar = familiar.filter((manifest) => manifest.path !== path);
  remember("manifests", familiar);
}
