// The page from which our owner uses the node. This file moves between its
// sections and keeps them up to date. Each section has a file of its own.

import { wantedJobs } from "./archive.js";
import { showCredits } from "./credits.js";
import { find, tell } from "./draw.js";
import { showJobs, wantedLines } from "./jobs.js";
import { showLending } from "./lend.js";
import { offerTheTest } from "./lines.js";
import { showMachines } from "./machines.js";
import { askForMetrics } from "./metrics.js";
import { showName } from "./name.js";
import { ask, useCode } from "./node.js";
import { refreshQuestion } from "./question.js";
import { askForRanking } from "./ranking.js";
import { showSending } from "./send.js";
import { askForStatistics } from "./statistics.js";
import { keepWatching, showTerminal } from "./terminal.js";
import { showWishes } from "./wishes.js";

const TIME_BETWEEN_QUESTIONS = 1000;
const main = document.querySelector("main");

/** Shows the section that the address names, or the first one. */
function goToSection() {
  const links = [...document.querySelectorAll("nav a")];
  const current = links.find((link) => link.hash === location.hash) ?? links[0];
  for (const link of links) {
    document.querySelector(link.hash).hidden = link !== current;
    link.ariaCurrent = link === current ? "page" : null;
  }
  main.scrollTop = 0;
}

/** Asks the node how things are, and shows it. */
async function refresh() {
  let trouble = "";
  try {
    const status = await ask("/status", { ...wantedLines(), ...wantedJobs() });
    await askForMetrics(status);
    await askForRanking();
    // If this goes wrong, the next question about the status says why.
    askForStatistics(status).catch(() => {});
    showName(status);
    showLending(status);
    showMachines(status);
    offerTheTest(status);
    showWishes(status);
    showSending(status);
    showJobs(status);
    showTerminal(status);
    showCredits(status);
    refreshQuestion(status);
    main.hidden = false;
  } catch (error) {
    trouble = error.message;
  }
  find("trouble").textContent = trouble;
  // What is on the screen is old by now, so nothing can be done with it.
  main.inert = trouble !== "";
}

async function arrive() {
  await useCode();
  goToSection();
}

// Whatever goes wrong when our owner does something ends up here.
addEventListener("unhandledrejection", (event) => tell(event.reason.message));
addEventListener("hashchange", arrive);
addEventListener("refresh", refresh);

await arrive().catch((error) => tell(error.message));
keepWatching();
while (true) {
  await refresh();
  await new Promise((resume) => setTimeout(resume, TIME_BETWEEN_QUESTIONS));
}
