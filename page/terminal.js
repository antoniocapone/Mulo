// The section where our owner watches what the scripts of the jobs print, wherever they run.
// Nobody can write there.

import { coloured } from "./colours.js";
import { button, find, make, show } from "./draw.js";
import { ask } from "./node.js";

/** Often enough for a progress bar. */
const TIME_BETWEEN_LOOKS = 500;
/** With many more, the browser would become slow. The node remembers only half of these. */
const MOST_LINES = 2000;

const section = find("terminal");
const output = find("output");
const ended = find("ended");
const unfinished = find("unfinished");
const toTheEnd = find("to-the-end");

/** Which script our owner watches, such as { job: 12, screen: 1 }, if any. */
let chosen;
/** What is on the page: from which of the node's screens, and how many lines were seen. */
let shown = {};
/** Whether the last line stays in sight. Whoever goes up to read something again does not want
 *  to be taken away from there. */
let isFollowing = true;

/** The button that leads to what the scripts of a job print, if any has started. */
export function watchJob(job) {
  return watchButton(tabsOf([job]));
}

/** The same for a machine, while it works for us. */
export function watchMachine({ fingerprint }, { jobs }) {
  return watchButton(tabsOf(jobs).filter(({ job, worker }) =>
    job.is_running && worker.fingerprint === fingerprint));
}

function watchButton(tabs) {
  const watch = () => {
    location.hash = "#terminal";
    choose(mostInteresting(tabs));
    dispatchEvent(new Event("refresh"));
  };
  return tabs.length > 0 && button("Terminal", watch, "text");
}

/** What there is to watch, from the oldest job on. */
function tabsOf(jobs) {
  return jobs.toReversed().flatMap((job) => job.screens.map((tab) => ({ job, ...tab })));
}

/** Something that moves, if possible. Otherwise what has moved last. */
function mostInteresting(tabs) {
  return tabs.find((tab) => tab.is_running) ?? tabs.at(-1);
}

function choose({ job, number }) {
  chosen = { job: job.number, screen: number };
  showNews();
}

export function showTerminal({ jobs }) {
  const tabs = tabsOf(jobs);
  find("no-scripts").hidden = tabs.length > 0;
  find("watching").hidden = tabs.length === 0;
  if (section.hidden || tabs.length === 0) return;

  const isChosen = ({ job, number }) => job.number === chosen?.job && number === chosen.screen;
  if (!tabs.some(isChosen)) choose(mostInteresting(tabs));
  // Between two rounds nothing runs for a moment, but the tab stays.
  const useful = tabs.filter((tab) => tab.job.is_running || isChosen(tab));
  show(find("scripts"), ...useful.map((tab) => buttonOf(tab, isChosen(tab))));
  find("watched").textContent = describe(tabs.find(isChosen).job);
}

function buttonOf(tab, isChosen) {
  const { job, unit, worker, is_running } = tab;
  const parts = [`${job.number} ${job.name}`, worker.name, job.screens.length > 1 && `unit ${unit}`];
  const onclick = () => {
    choose(tab);
    dispatchEvent(new Event("refresh"));
  };
  return make("button", { type: "button", "aria-pressed": isChosen, onclick },
    parts.filter(Boolean).join(" · "),
    is_running && make("span", { class: "lamp", title: "It is running" }, " ●"));
}

function describe({ number, state, time_left, log }) {
  const now = [state, time_left && `${time_left} left`].filter(Boolean).join(", ");
  return `Job ${number}: ${now}.${log ? ` All that it has said is in ${log}` : ""}`;
}

/** Looks for news as long as the page is open. */
export async function keepWatching() {
  while (true) {
    // If this goes wrong, the next question about the status says why.
    await showNews().catch(() => {});
    await new Promise((resume) => setTimeout(resume, TIME_BETWEEN_LOOKS));
  }
}

async function showNews() {
  if (!chosen || section.hidden || document.hidden) return;
  const before = { chosen, shown };
  const news = await ask("/screen", { ...chosen, ...shown });
  // In the meantime, our owner may have chosen another one.
  if (chosen !== before.chosen || shown !== before.shown) return;

  const isAnother = news.id !== shown.id;
  if (isAnother) ended.replaceChildren();
  ended.append(...news.lines.map(lineOf));
  while (ended.childElementCount > MOST_LINES) ended.firstElementChild.remove();
  unfinished.replaceChildren(...news.unfinished.map(lineOf));
  if (isAnother || isFollowing) goToTheEnd();
  shown = { id: news.id, seen: news.seen };
}

function lineOf(line) {
  return make("div", {}, ...coloured(line));
}

function goToTheEnd() {
  output.scrollTop = output.scrollHeight;
  follow(true);
}

/** Keeps the last line in sight from now on, or not. */
function follow(wanted) {
  isFollowing = wanted;
  toTheEnd.hidden = wanted;
}

toTheEnd.onclick = goToTheEnd;
output.onscroll = () => {
  const isAtTheEnd = output.scrollTop + output.clientHeight > output.scrollHeight - 5;
  follow(isAtTheEnd);
};
