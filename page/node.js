// Talks to the node that serves this page. src/page/mod.rs is the other side.
//
// The address that "mulo open" gives to the browser ends with a code, which is
// worth the key that every question needs. The key lasts as long as this tab.

/** Exchanges the code in the address, if there is one, for the key. */
export async function useCode() {
  const code = new URLSearchParams(location.hash.slice(1)).get("code");
  if (!code) return;
  // The code works only once, so it is not worth a place in the history.
  history.replaceState(null, "", "#lend");
  const key = await answerTo("/key", { method: "POST", body: code });
  sessionStorage.setItem("key", await key.text());
}

/** Asks for something, such as "/status". What is undefined in `wanted` is left out. */
export async function ask(path, wanted = {}) {
  const known = Object.entries(wanted).filter(([, value]) => value !== undefined);
  const answer = await answerTo(`${path}?${new URLSearchParams(known)}`);
  return answer.json();
}

/**
 * Keeps an answer up to date without asking too often, if it takes some work to find it. The
 * function that this returns can be called at every refresh. It asks only if the subject is a
 * new one, or this much time has passed since the last answer, and somebody is looking.
 */
export function askAgainAfter(time) {
  let latest = {};
  let isAsking = false;
  return async (subject, question) => {
    const isRecent = latest.subject === subject && Date.now() < latest.time + time;
    if (document.hidden || isAsking || isRecent) return;
    isAsking = true;
    try {
      await question();
    } finally {
      latest = { subject, time: Date.now() };
      isAsking = false;
    }
  };
}

/** Gives one of the commands in src/commands.rs. Returns the lines of its answer. */
export async function command(request) {
  const answer = await answerTo("/command", { method: "POST", body: JSON.stringify(request) });
  dispatchEvent(new Event("refresh"));
  return answer.json();
}

/** Throws an error that our owner can read, if the answer is not a good one. */
async function answerTo(path, options = {}) {
  const headers = {
    Authorization: `Bearer ${sessionStorage.getItem("key")}`,
    "Content-Type": "application/json",
  };
  const answer = await fetch(path, { headers, ...options }).catch(() => {
    throw new Error('The node is not running. Start it with "mulo start"');
  });
  if (!answer.ok) throw new Error(await answer.text());
  return answer;
}
