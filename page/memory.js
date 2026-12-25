// What this browser remembers for our owner from one visit to the next.

export function recall(name, usual) {
  return JSON.parse(localStorage.getItem(name)) ?? usual;
}

export function remember(name, value) {
  localStorage.setItem(name, JSON.stringify(value));
}
