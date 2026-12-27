// The section where our owner chooses a job and sends it.

import { pickManifest } from "./chooser.js";
import { button, count, find, make, picture, show } from "./draw.js";
import { recall, remember } from "./memory.js";
import { ask, command } from "./node.js";
import { askForText } from "./question.js";
import { leaveOutStrangers, machineButtons } from "./where.js";

const MOST_FAMILIAR = 5;
const form = find("chosen");

/** The job that our owner is looking at, as the node describes it. */
let chosen;
/** The fingerprints of the only machines that it may go to. If there are none, it may go to all. */
let machines = [];
/** The path and the name of the manifests that were chosen before. */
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

form.onsubmit = async (event) => {
  event.preventDefault();
  const results = form.elements.results.value.trim();
  const manifests = [chosen.path];
  await command({ Submit: { manifests, results, on: machines, follow: false } });
  chosen = undefined;
  location.hash = "jobs";
};

export function showSending(status) {
  show(find("familiar"), ...familiar.map(tile));
  form.hidden = !chosen;
  if (!chosen) return;

  machines = leaveOutStrangers(status, machines);
  const rows = [
    ["Split into", describeWork(chosen.work)],
    ["Each gets a part of", chosen.work.units > 1 && chosen.work.divide.join(" and ")],
    ["Also keeps", chosen.work.best && `the round with the ${chosen.work.best}`],
    ["Each needs", describeLimits(chosen.limits)],
    ["Brings", chosen.libraries.join(", ")],
    ["Waits for", chosen.waits_for.map((job) => `job ${job}`).join(" and ")],
    ["Goes to", machineButtons(status, machines, pickMachines)],
    [`Not to ${status.name}`, chosen.problem_here && `Because ${chosen.problem_here}`],
    ["Its files", button(chosen.folder, openFiles, "text")],
  ];
  const rowsToShow = rows.filter(([, content]) => content);
  find("chosen-name").textContent = chosen.name;
  show(find("chosen-plan"), ...rowsToShow.flatMap(([title, content]) =>
    [make("dt", {}, title), make("dd", {}, content)]));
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

function describeWork({ kind, rounds, units }) {
  const each = count(units, "unit");
  return kind === "map" ? each : `${count(rounds, "round")} of ${each}`;
}

function describeLimits({ cpus, memory, gpu, timeout }) {
  const needs = [count(cpus, "CPU"), memory];
  if (gpu === "required") needs.push("a GPU");
  if (gpu === "preferred") needs.push("a GPU if there is one");
  return `${needs.join(", ")}, for ${timeout} at most`;
}

async function choose(path) {
  // If there is something wrong with it, it is not worth remembering.
  familiar = familiar.filter((manifest) => manifest.path !== path);
  try {
    chosen = { path, ...(await ask("/manifest", { path })) };
    machines = [];
    form.elements.results.value = chosen.results;
    familiar = [{ path, name: chosen.name }, ...familiar].slice(0, MOST_FAMILIAR);
  } finally {
    remember("manifests", familiar);
    dispatchEvent(new Event("refresh"));
  }
}
