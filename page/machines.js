// The other machines: which ones are around, and which ones our owner trusts.

import { button, count, find, make, picture, show } from "./draw.js";
import { command } from "./node.js";
import { askOwner } from "./question.js";

export function showMachines(status) {
  const { peers } = status;
  show(find("strangers"), ...peers.filter(isStranger).map(invitation));
  const nobody = make("p", { class: "card soft" },
    "There is no other machine yet. Start Mulo on another one.");
  const rows = peers.map((peer) => rowOf(peer, status));
  show(find("machines"), ...(rows.length ? rows : [nobody]));

  find("own-key").textContent = status.key;
  find("own-port").textContent = status.port;
}

function isStranger(peer) {
  return peer.state.is === "stranger";
}

function invitation(peer) {
  return make("div", { class: "card stranger" },
    make("span", {}, make("b", {}, peer.name), " is nearby. Do you want to share your machines?"),
    button("Trust", () => trust(peer), "filled"));
}

function rowOf(peer, us) {
  return make("div", { class: `card machine ${peer.state.is}` },
    picture("machine"),
    make("div", {}, make("b", {}, peer.name), make("p", {}, describe(peer, us))),
    isStranger(peer)
      ? button("Trust", () => trust(peer))
      : button("Stop trusting", () => stopTrusting(peer), "text"));
}

function describe({ state, wrong }, us) {
  const text = {
    connected: "Ready",
    waiting: `Now trust ${us.name} on that machine too. Its code is ${us.fingerprint}`,
    unreachable: `Cannot be reached: ${state.why}`,
    away: "Not around",
    stranger: "Not trusted yet",
  }[state.is];
  return wrong ? `${text} · ${count(wrong, "wrong result")} so far` : text;
}

async function trust({ name, fingerprint }) {
  const agrees = await askOwner({
    title: `Trust ${name}?`,
    text: "Look at the other machine: it must show this same code. You will run jobs on each "
      + "other, in closed containers without network.",
    code: fingerprint,
    yes: "It is the same",
  });
  if (agrees) await command({ Trust: { node: fingerprint } });
}

async function stopTrusting({ name, fingerprint }) {
  const agrees = await askOwner({
    title: `Stop trusting ${name}?`,
    text: "You will no longer run jobs on each other. What it did for you is remembered.",
    yes: "Stop trusting",
  });
  if (agrees) await command({ Distrust: { node: fingerprint } });
}

find("missing").onsubmit = async (event) => {
  event.preventDefault();
  const form = event.target;
  const { key, address } = form.elements;
  await command({ Trust: { node: key.value.trim(), address: address.value.trim() } });
  form.reset();
};
