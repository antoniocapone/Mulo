// What machines say about themselves: what they are, and how busy they are now.
//
// A machine has to measure itself to answer, and this keeps its GPU awake. So
// they are asked only while our owner has them on the screen.

import { find, make } from "./draw.js";
import { ask } from "./node.js";

const TIME_BETWEEN_QUESTIONS = 3000;

/** What each machine has said, line by line, under its fingerprint. */
let descriptions = {};
/** What the last question was about, and when it was answered. */
let latest = {};
let isAsking = false;

/** To be called every second. Nobody waits for the answers, which may take some seconds. */
export async function askForStatistics({ fingerprint, lending }) {
  const section = ["lend", "send"].find((name) => !find(name).hidden);
  // Whoever hides something wants to see at once that it is gone.
  const subject = [section, ...lending.hidden].join();
  const isRecent = latest.subject === subject && Date.now() < latest.time + TIME_BETWEEN_QUESTIONS;
  if (!section || document.hidden || isAsking || isRecent) return;
  isAsking = true;
  try {
    descriptions = section === "send"
      ? await ask("/machines")
      // To choose what to hide, our owner looks at this machine alone.
      : { [fingerprint]: await ask("/machine") };
    latest = { subject, time: Date.now() };
  } finally {
    isAsking = false;
  }
}

/** What a machine says about itself, in some lines that are ready for the screen. */
export function describeMachine({ fingerprint }) {
  const lines = descriptions[fingerprint] ?? [];
  return lines.map((line) => make("p", { class: "description" }, line));
}
