// The other machines: which ones are around, and which ones our owner trusts.

import { button, count, find, make, picture, show } from "./draw.js";
import { recall, remember } from "./memory.js";
import { command } from "./node.js";
import { askForText, askOwner } from "./question.js";
import { describeMachine } from "./statistics.js";
import { watchMachine } from "./terminal.js";

/** The fingerprints of machines whose requests our owner does not want to see. */
let refused = recall("refused", []);

export function showMachines(status) {
  const { peers } = status;
  const requests = peers.filter(({ state, fingerprint }) =>
    state.is === "asking" && !refused.includes(fingerprint));
  show(find("requests"), ...requests.map(request));
  find("alone").hidden = requests.length > 0 || peers.some((peer) => peer.is_trusted);

  const nobody = make("p", { class: "card soft" },
    "There is no other machine yet. Start Mulo on another one.");
  const rows = peers.map((peer) => rowOf(peer, status));
  show(find("machines"), ...(rows.length ? rows : [nobody]));

  find("own-key").textContent = status.key;
  find("own-port").textContent = status.port;
}

function request(peer) {
  return make("div", { class: "card request" },
    make("span", {}, make("b", {}, peer.name), " would like to share machines with you"),
    make("span", {},
      button("Refuse", () => refuse(peer), "text"),
      button("Answer", () => trust(peer), "filled")));
}

function rowOf(peer, us) {
  return make("div", { class: `card machine ${peer.state.is}` },
    picture("machine"),
    make("div", {},
      make("b", {}, peer.name),
      peer.own_name && ` (${peer.own_name})`,
      peer.is_trusted && make("button", {
        type: "button", class: "pencil", onclick: () => giveNickname(peer),
        "aria-label": `Give a nickname to ${peer.name}`,
      }, picture("pencil")),
      make("p", {}, describe(peer)),
      peer.state.is === "waiting" && make("p", { class: "code" }, us.fingerprint),
      ...describeMachine(peer)),
    make("span", { class: "actions" },
      watchMachine(peer, us),
      peer.is_trusted
        ? button("Stop trusting", () => stopTrusting(peer), "text")
        : button("Trust", () => trust(peer))));
}

function describe({ state, can_be_woken, sending, receiving, wrong }) {
  const text = {
    connected: state.until ? `Ready until ${state.until}` : "Ready",
    resting: "Not lent at the moment",
    waiting: "Now answer the request on that machine. It must show this code:",
    incompatible: "It has another version of Mulo: update both machines",
    unreachable: `Cannot be reached: ${state.why}`,
    away: "Not around",
    stranger: "Not trusted yet",
    asking: "Would like to share machines with you",
  }[state.is];
  const others = [
    can_be_woken && "a job will wake it if it is asleep",
    sending && `${sending} to it`,
    receiving && `${receiving} from it`,
    wrong && `${count(wrong, "wrong result")} so far`,
  ];
  return [text, ...others.filter(Boolean)].join(" · ");
}

async function trust({ name, fingerprint }) {
  const agrees = await askOwner({
    title: `Trust ${name}?`,
    text: "Look at the other machine: it must show this same code. You will run jobs on each "
      + "other, in closed containers without network, and see how busy each machine is and how "
      + "much others did for each of you.",
    code: fingerprint,
    yes: "It is the same",
  });
  if (!agrees) return;
  await command({ Trust: { node: fingerprint } });
  refused = refused.filter((other) => other !== fingerprint);
  remember("refused", refused);
}

async function giveNickname({ name, own_name, fingerprint }) {
  const itself = own_name ?? name;
  const nickname = await askForText(own_name ? name : "", {
    title: `What do you call ${itself}?`,
    text: `Nobody else sees this nickname. Without one, it is called ${itself}.`,
    yes: "Save",
  });
  if (nickname === undefined) return;
  await command({ Nickname: { machine: fingerprint, nickname: nickname.trim() || null } });
}

function refuse({ fingerprint }) {
  refused = [...refused, fingerprint];
  remember("refused", refused);
  dispatchEvent(new Event("refresh"));
}

async function stopTrusting({ name, fingerprint }) {
  const agrees = await askOwner({
    title: `Stop trusting ${name}?`,
    text: "You will no longer run jobs on each other. What it did for you is remembered.",
    yes: "Stop trusting",
  });
  if (!agrees) return;
  // The other machine still trusts us, so it would ask at once.
  refuse({ fingerprint });
  await command({ Distrust: { node: fingerprint } });
}

find("missing").onsubmit = async (event) => {
  event.preventDefault();
  const form = event.target;
  const { key, address } = form.elements;
  await command({ Trust: { node: key.value.trim(), address: address.value.trim() } });
  form.reset();
};
