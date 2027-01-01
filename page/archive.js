// What helps our owner when there are many jobs: the search, the notes, and a way to get
// back the space that old results take. src/notes.rs and src/cleaning.rs do the work.

import { button, count, find, make, tell } from "./draw.js";
import { ask, command } from "./node.js";
import { askWith } from "./question.js";

const search = find("search");
search.oninput = () => dispatchEvent(new Event("refresh"));
find("free-space").onclick = freeSpace;

/** What to ask the node, besides the usual. */
export function wantedJobs() {
  return { search: search.value };
}

/** The note of a job, if it has one. */
export function noteOf({ note, is_cleaned }) {
  const labels = [...note.labels, ...(note.is_kept ? ["kept"] : [])];
  return [
    note.text && make("p", { class: "note" }, note.text),
    labels.length > 0 && make("p", { class: "labels" },
      ...labels.map((label) => button(label, () => searchFor(label)))),
    is_cleaned && make("p", { class: "soft" }, "Its results were deleted to free space."),
  ];
}

/** A label shows all the jobs that have it. */
function searchFor(label) {
  search.value = label;
  dispatchEvent(new Event("refresh"));
}

/** The button to write a note, or to change it. */
export function writeNote(job) {
  return button("Note", () => askForNote(job), "text");
}

async function askForNote({ number, name, note }) {
  const text = make("textarea", { rows: 3, maxlength: 500 });
  text.value = note.text;
  const labels = make("input", { value: [...note.labels].join(", "), autocomplete: "off" });
  const keep = make("input", { type: "checkbox", role: "switch" });
  keep.checked = note.is_kept;
  const agrees = await askWith({
    title: `Note for job ${number}, ${name}`,
    text: "With a note, this job stays in the list even when there are many newer ones.",
    yes: "Save",
  }, make("label", { class: "field" }, "What to remember ", text),
  make("label", { class: "field" }, "Labels, with a comma between them ", labels),
  make("label", { class: "row" }, make("span", {}, "Never delete its results to free space"), keep));
  if (!agrees) return;
  const wanted = labels.value.split(",").map((label) => label.trim()).filter(Boolean);
  const changes = {
    text: text.value,
    label: wanted,
    no_label: note.labels.filter((label) => !wanted.includes(label)),
    keep: keep.checked,
    no_keep: !keep.checked,
  };
  await command({ Annotate: { job: number, changes } });
}

/** Shows how much space old results take, and deletes those that our owner chooses. */
async function freeSpace() {
  const jobs = await ask("/cleanable");
  if (!jobs.length) {
    tell("There is nothing to delete: no job that has ended has left results, besides those to keep.");
    return;
  }
  const chosen = new Set();
  const line = ({ number, name, settings, note, state, size }) => {
    const box = make("input", { type: "checkbox" });
    box.onchange = () => {
      if (box.checked) chosen.add(number);
      else chosen.delete(number);
    };
    const more = [state, settings, note].filter(Boolean).join(" · ");
    return make("label", {}, box,
      make("span", {}, `Job ${number}, ${name}`, make("span", { class: "soft" }, more)),
      make("span", {}, size));
  };
  const agrees = await askWith({
    title: "Free space",
    text: "Choose the jobs whose results you no longer need. Their metrics, logs and recipes stay, "
      + "but they cannot be resumed any more.",
    yes: "Go on",
  }, make("div", { class: "cleanable" }, ...jobs.map(line)));
  if (agrees && chosen.size) await deleteResults(jobs.filter(({ number }) => chosen.has(number)));
}

async function deleteResults(jobs) {
  const numbers = jobs.map(({ number }) => number);
  const sizes = jobs.map(({ number, size }) => `job ${number} (${size})`);
  const agrees = await askWith({
    title: `Delete the results of ${count(jobs.length, "job")}?`,
    text: `These are those of ${sizes.join(", ")}. This cannot be undone.`,
    yes: "Delete",
  });
  if (agrees) tell((await command({ Clean: { jobs: numbers, is_sure: true } })).join(" "));
}
