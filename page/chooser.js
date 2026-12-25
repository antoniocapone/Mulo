// The dialog where our owner looks for a manifest. The browser cannot tell us
// where a file is, so the node shows its folders.

import { find, make, picture, show } from "./draw.js";
import { recall, remember } from "./memory.js";
import { ask } from "./node.js";

const dialog = find("chooser");
const { path } = find("place").elements;

find("place").onsubmit = (event) => {
  event.preventDefault();
  const place = path.value.trim();
  return place.endsWith(".toml") ? dialog.close(place) : lookInto(place);
};

/** Returns the path of a manifest, or nothing if our owner changes idea. */
export function pickManifest() {
  dialog.returnValue = "";
  dialog.showModal();
  lookInto(recall("folder")).catch(() => lookInto());
  return new Promise((answer) => {
    dialog.onclose = () => answer(dialog.returnValue);
  });
}

/** Shows what is in a folder, or in our owner's home if none is given. */
async function lookInto(place) {
  const folder = await ask("/folder", place ? { path: place } : {});
  remember("folder", folder.path);
  path.value = folder.path;

  const inside = (name) => `${folder.path === "/" ? "" : folder.path}/${name}`;
  const entries = [
    ...folder.manifests.map((name) => entry("manifest", name, () => dialog.close(inside(name)))),
    ...folder.folders.map((name) => entry("folder", name, () => lookInto(inside(name)))),
  ];
  if (folder.parent) entries.unshift(entry("up", "Up", () => lookInto(folder.parent)));
  show(find("entries"), ...entries);
  find("entries").scrollTop = 0;
}

function entry(image, text, onclick) {
  return make("button", { type: "button", onclick }, picture(image), text);
}
