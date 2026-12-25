// The section that shows how much the machines did for each other.

import { find, make, show } from "./draw.js";

export function showCredits({ peers }) {
  const trusted = peers.filter((peer) => peer.state.is !== "stranger");
  const shares = trusted.map(({ name, share }) =>
    make("div", {}, make("b", {}, `${Math.round(100 * share)}%`), name));
  show(find("shares"), ...shares);
  // As wide as the share, but never so narrow that it cannot be read.
  const widths = trusted.map(({ share }) => `minmax(84px, ${100 * share}fr)`);
  find("shares").style.gridTemplateColumns = widths.join(" ");

  const nobody = make("p", { class: "card soft" },
    "Nobody yet. The machines that you trust will be here.");
  const most = Math.max(1, ...trusted.flatMap((peer) => [peer.received, peer.given]));
  const accounts = trusted.map((peer) => account(peer, most));
  show(find("accounts"), ...(accounts.length ? accounts : [nobody]));
}

/** Compares two numbers of credits, with bars that are full at `most`. */
function account({ name, received, given, signed }, most) {
  const bar = (title, credits) => [
    make("span", {}, title),
    make("progress", { max: most, value: credits }),
    make("span", {}, write(credits)),
  ];
  return make("div", { class: "card" },
    make("b", {}, name),
    make("div", { class: "bars" },
      ...bar("It did for you", received),
      ...bar("You did for it", given)),
    given > 0 && make("p", { class: "soft" }, `It has accepted ${write(signed)} of your work.`));
}

function write(credits) {
  return Math.round(credits).toLocaleString("en");
}
