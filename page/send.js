// The section where our owner chooses a job and sends it.

import { pickManifest } from "./chooser.js";
import { count, find, make, picture, show } from "./draw.js";
import { ask, command } from "./node.js";

const MOST_REMEMBERED = 5;
const form = find("chosen");

/** The job that our owner is looking at, as the node describes it. */
let chosen;
/** The path and the name of the manifests that were chosen before. */
let remembered = JSON.parse(localStorage.getItem("manifests") ?? "[]");

find("open").onclick = async () => {
  const path = await pickManifest();
  if (path) await choose(path);
};

form.onsubmit = async (event) => {
  event.preventDefault();
  const results = form.elements.results.value.trim();
  await command({ Submit: { manifest: chosen.path, results, follow: false } });
  chosen = undefined;
  location.hash = "jobs";
};

export function showSending(status) {
  show(find("remembered"), ...remembered.map(tile));
  form.hidden = !chosen;
  if (!chosen) return;

  const connected = status.peers.filter((peer) => peer.state.is === "connected");
  const machines = connected.map((peer) => peer.name);
  if (!chosen.problem_here) machines.unshift(status.name);
  const rows = [
    ["Split into", describeWork(chosen.work)],
    ["Each needs", describeLimits(chosen.limits)],
    ["Goes to", machines.join(", ") || "The first machine that can run it"],
  ];
  if (chosen.problem_here) rows.push([`Not to ${status.name}`, `Because ${chosen.problem_here}`]);
  find("chosen-name").textContent = chosen.name;
  show(find("chosen-plan"), ...rows.flatMap(([title, text]) =>
    [make("dt", {}, title), make("dd", {}, text)]));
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
  remembered = remembered.filter((manifest) => manifest.path !== path);
  try {
    chosen = { path, ...(await ask("/manifest", { path })) };
    form.elements.results.value = chosen.results;
    remembered = [{ path, name: chosen.name }, ...remembered].slice(0, MOST_REMEMBERED);
  } finally {
    localStorage.setItem("manifests", JSON.stringify(remembered));
    dispatchEvent(new Event("refresh"));
  }
}
