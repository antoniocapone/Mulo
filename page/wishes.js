// The libraries that other machines would like to bring here, and that our owner
// has not allowed.

import { button, find, make, show } from "./draw.js";
import { recall, remember } from "./memory.js";
import { command } from "./node.js";

/** Those that our owner does not want to be asked about again. */
let refused = recall("refused libraries", []);

export function showWishes({ wishes }) {
  const cards = [];
  for (const { name, libraries } of wishes) {
    const wanted = libraries.filter((library) => !refused.includes(library));
    if (wanted.length) cards.push(wish(name, wanted));
  }
  show(find("wishes"), ...cards);
}

function wish(name, libraries) {
  return make("div", { class: "card request" },
    make("div", {},
      make("b", {}, name), ` would like to bring ${libraries.join(" and ")}`,
      make("p", {}, "What you allow may come in any version, with all that it needs.")),
    make("span", {},
      button("Refuse", () => refuse(libraries), "text"),
      button("Allow", () => command({ Share: { allow: libraries } }), "filled")));
}

function refuse(libraries) {
  refused = [...refused, ...libraries];
  remember("refused libraries", refused);
  dispatchEvent(new Event("refresh"));
}
