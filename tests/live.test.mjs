// The page script runs here on stand-ins for the browser: EventSource, fetch, DOMParser and the
// document. They cannot show a real parse or a real event stream, so tests/serve.rs covers the
// served script and the /events stream against the real server. They also cannot show the layout
// of the picture view or the Esc key that closes a dialog, which only a browser shows.
import assert from "node:assert/strict";
import test from "node:test";
import { readFile } from "node:fs/promises";
import { setImmediate } from "node:timers/promises";

test("an older response cannot replace the latest save", async () => {
  // Given: a page with a pending body from its first reload.
  let events;
  globalThis.location = { pathname: "/chapter.md" };
  globalThis.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      assert.equal(url, "/events?/chapter.md");
      events = this;
    }
  };
  const shown = [];
  globalThis.document = { body: { replaceWith: body => shown.push(body) }, addEventListener() {} };
  globalThis.window = { scrollY: 24, scrollTo() {} };
  globalThis.DOMParser = class {
    parseFromString(text) { return { title: text, body: text }; }
  };
  let finishFirst;
  const first = new Promise(resolve => { finishFirst = resolve; });
  const bodies = [first, Promise.resolve("latest")];
  globalThis.fetch = async () => ({ ok: true, text: () => bodies.shift() });
  await import("../src/live.js");
  events.dispatchEvent(new Event("message"));
  await setImmediate();

  // When: the second save finishes first.
  events.dispatchEvent(new Event("message"));
  await setImmediate();
  assert.deepEqual(shown, ["latest"]);
  finishFirst("earlier");
  await setImmediate();

  // Then: the page and its title still show the latest save.
  assert.deepEqual(shown, ["latest"]);
  assert.equal(document.title, "latest");
});

/// A page element with only what the page script reads: its tag, its attributes, its place in the
/// tree, its events, and the dialog calls. A click goes to the element and then to each parent.
class Element extends EventTarget {
  constructor(tag, properties = {}, children = []) {
    super();
    this.tagName = tag.toUpperCase();
    this.parent = null;
    this.children = [];
    this.classes = new Set();
    this.classList = {
      toggle: name => (this.classes.has(name) ? this.classes.delete(name) : this.classes.add(name)),
      contains: name => this.classes.has(name),
    };
    this.textContent = "";
    Object.assign(this, properties);
    this.append(...children);
  }
  set className(names) { this.classes = new Set(names.split(" ").filter(Boolean)); }
  append(...nodes) {
    for (const node of nodes) {
      node.remove();
      node.parent = this;
      this.children.push(node);
    }
  }
  remove() {
    if (this.parent) this.parent.children = this.parent.children.filter(child => child !== this);
    this.parent = null;
  }
  replaceWith(node) {
    const parent = this.parent;
    this.remove();
    parent.append(node);
  }
  closest(selector) {
    const tags = selector.split(",").map(tag => tag.trim().toUpperCase());
    for (let node = this; node; node = node.parent) {
      if (tags.includes(node.tagName)) return node;
    }
    return null;
  }
  querySelectorAll(selector) {
    const found = [];
    const walk = node => node.children.forEach(child => {
      if (child.closest(selector) === child) found.push(child);
      walk(child);
    });
    walk(this);
    return found;
  }
  get body() { return this.children.find(child => child.tagName === "BODY"); }
  createElement(tag) { return new Element(tag); }
  showModal() { this.open = true; }
  close() {
    if (!this.open) return;
    this.open = false;
    this.dispatchEvent(new Event("close"));
  }
}

/// A click on `element`, as each parent up to the document receives it.
class Click extends Event {
  constructor(element) {
    super("click");
    this.element = element;
  }
  get target() { return this.element; }
}

function click(element) {
  for (let node = element; node; node = node.parent) node.dispatchEvent(new Click(element));
}

/// Runs a fresh copy of the page script on `body`, and returns the save trigger. Node keeps one
/// copy of an imported script, so each run reads the source again.
async function load(body) {
  let events;
  globalThis.location = { pathname: "/guide.md" };
  globalThis.EventSource = class extends EventTarget {
    constructor() {
      super();
      events = this;
    }
  };
  globalThis.window = { scrollY: 0, scrollTo() {} };
  globalThis.document = new Element("#document", {}, [body]);
  new Function(await readFile(new URL("../src/live.js", import.meta.url), "utf8"))();
  return { save: () => events.dispatchEvent(new Event("message")) };
}

function picture(src, alt) {
  return new Element("img", { src, alt });
}

function shownView() {
  return document.body.querySelectorAll("dialog").find(view => view.open);
}

test("a click on a picture shows it over the page until the reader closes it", async () => {
  // Given: a page with a picture.
  const screenshot = picture("http://host/shot.png", "The orbit view");
  await load(new Element("body", {}, [new Element("p", {}, [screenshot])]));

  // When: the reader clicks it.
  click(screenshot);

  // Then: a dialog shows the same picture with its description, and a close leaves no dialog.
  const view = shownView();
  const [large] = view.querySelectorAll("img");
  assert.equal(large.src, "http://host/shot.png");
  assert.ok(view.querySelectorAll("p").some(caption => caption.textContent === "The orbit view"));
  view.querySelectorAll("button")[0].dispatchEvent(new Event("click"));
  assert.deepEqual(document.body.querySelectorAll("dialog"), []);
});

test("a picture inside a link follows the link", async () => {
  // Given: a badge that links to another page.
  const badge = picture("http://host/badge.svg", "Build");
  await load(new Element("body", {}, [new Element("a", {}, [badge])]));

  // When:
  click(badge);

  // Then:
  assert.equal(shownView(), undefined);
});

test("a save keeps the open picture open on the new page", async () => {
  // Given: an open picture.
  const first = picture("http://host/shot.png", "Before");
  const { save } = await load(new Element("body", {}, [first]));
  click(first);
  const again = picture("http://host/shot.png", "After");
  globalThis.fetch = async () => ({ ok: true, text: async () => "saved" });
  globalThis.DOMParser = class {
    parseFromString() { return { title: "Guide", body: new Element("body", {}, [again]) }; }
  };

  // When: a save reloads the page.
  save();
  await setImmediate();

  // Then: the new page shows the picture over it, with the new description.
  const view = shownView();
  assert.ok(view.querySelectorAll("p").some(caption => caption.textContent === "After"));
});

test("a click on the opened picture switches between the window size and its actual size", async () => {
  // Given: an open picture.
  const screenshot = picture("http://host/shot.png", "The orbit view");
  await load(new Element("body", {}, [screenshot]));
  click(screenshot);
  const view = shownView();
  const [large] = view.querySelectorAll("img");

  // When: the reader clicks the opened picture, then clicks it again.
  click(large);
  const actual = view.classList.contains("actual");
  click(large);

  // Then: the first click shows its actual size, the second fits it again, and it stays open.
  assert.deepEqual([actual, view.classList.contains("actual"), view.open], [true, false, true]);
});
